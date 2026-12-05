//! Stockage local des identifiants (un fichier JSON par nom, `0600`, écrit atomiquement).
//!
//! - Répertoire : [`osmose_proto::paths::credentials_dir`] (`0700`).
//! - Écriture : fichier temporaire `0600` dans le **même** répertoire, `fsync`, `rename`, `fsync`
//!   du répertoire : un lecteur voit l'ancien contenu ou le nouveau, jamais un fichier partiel.
//! - Chiffrement au repos optionnel : `systemd-creds encrypt --user` / `decrypt --user` quand c'est
//!   disponible (sondé une seule fois par processus). Le secret transite par stdin/stdout, jamais
//!   par la ligne de commande. Sinon : JSON en clair, `0600`.
//! - Aucun contenu n'est journalisé.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

/// Binaire système utilisé pour le chiffrement (chemin absolu).
pub const SYSTEMD_CREDS: &str = "/usr/bin/systemd-creds";
/// Taille maximale d'un fichier d'identifiants.
const MAX_FILE: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// JSON en clair, fichier `0600`.
    Plain,
    /// Chiffré avec `systemd-creds --user` (fichier `.cred`, `0600`).
    SystemdCreds,
}

#[derive(Debug, Clone)]
pub struct CredentialStore {
    dir: PathBuf,
    /// `true` : chiffrer si `systemd-creds --user` fonctionne (sondé au premier usage).
    auto_encrypt: bool,
    /// Programme de chiffrement, chemin absolu ([`SYSTEMD_CREDS`] hors tests).
    program: PathBuf,
}

impl CredentialStore {
    /// Stockage de l'utilisateur courant ; chiffré si `systemd-creds --user` fonctionne.
    pub fn user_default() -> Self {
        Self { dir: osmose_proto::paths::credentials_dir(), auto_encrypt: true, program: PathBuf::from(SYSTEMD_CREDS) }
    }

    /// Stockage en clair dans `dir` (tests, outils).
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), auto_encrypt: false, program: PathBuf::from(SYSTEMD_CREDS) }
    }

    /// Stockage dans `dir` chiffré par `program` (interface de `systemd-creds` : `encrypt|decrypt
    /// --user --name=<nom> - -`) s'il fonctionne. Sert aux tests ; `program` doit être absolu.
    pub fn encrypted_at(dir: impl Into<PathBuf>, program: impl Into<PathBuf>) -> Self {
        let program = program.into();
        assert!(program.is_absolute(), "programme de chiffrement : chemin absolu requis");
        Self { dir: dir.into(), auto_encrypt: true, program }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Protection effective (la sonde `systemd-creds` n'est exécutée qu'une fois par processus).
    pub fn protection(&self) -> Protection {
        if self.auto_encrypt { probe(&self.program) } else { Protection::Plain }
    }

    /// Date de dernière modification de l'enregistrement (pour détecter une mise à jour externe).
    pub fn modified(&self, name: &str) -> Option<std::time::SystemTime> {
        Self::check_name(name).ok()?;
        fs::metadata(self.cred_path(name))
            .or_else(|_| fs::metadata(self.plain_path(name)))
            .and_then(|m| m.modified())
            .ok()
    }

    fn check_name(name: &str) -> io::Result<()> {
        let ok = !name.is_empty()
            && name.len() <= 64
            && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-');
        if ok { Ok(()) } else { Err(io::Error::new(io::ErrorKind::InvalidInput, "nom d'identifiant invalide")) }
    }

    fn plain_path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.json"))
    }

    fn cred_path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.cred"))
    }

    /// Crée le répertoire (`0700`) et corrige ses droits s'il existe déjà.
    fn ensure_dir(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let meta = fs::symlink_metadata(&self.dir)?;
        if !meta.is_dir() {
            return Err(io::Error::other("le répertoire des identifiants n'est pas un répertoire"));
        }
        if meta.permissions().mode() & 0o777 != 0o700 {
            fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    /// Lit un enregistrement. `None` s'il est absent, illisible ou invalide.
    pub fn load_json(&self, name: &str) -> Option<Value> {
        Self::check_name(name).ok()?;
        let cred = self.cred_path(name);
        if cred.exists() {
            let data = read_limited(&cred).ok()?;
            let clear = match systemd_creds(
                &self.program,
                &["decrypt", "--user", &format!("--name={name}"), "-", "-"],
                &data,
            ) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!("déchiffrement des identifiants « {name} » impossible : {e}");
                    return None;
                }
            };
            return serde_json::from_slice(&clear).ok();
        }
        let data = read_limited(&self.plain_path(name)).ok()?;
        match serde_json::from_slice(&data) {
            Ok(v) => Some(v),
            Err(_) => {
                tracing::warn!("fichier d'identifiants « {name} » invalide, ignoré");
                None
            }
        }
    }

    /// Écrit un enregistrement atomiquement (`0600`).
    pub fn save_json(&self, name: &str, value: &Value) -> io::Result<()> {
        Self::check_name(name)?;
        self.ensure_dir()?;
        let clear = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
        match self.protection() {
            Protection::SystemdCreds => {
                match systemd_creds(&self.program, &["encrypt", "--user", &format!("--name={name}"), "-", "-"], &clear)
                {
                    Ok(enc) => {
                        write_atomic(&self.dir, &self.cred_path(name), &enc)?;
                        remove_if_exists(&self.plain_path(name))?;
                        return Ok(());
                    }
                    Err(e) => tracing::warn!("chiffrement indisponible ({e}) : enregistrement en clair (0600)"),
                }
                write_atomic(&self.dir, &self.plain_path(name), &clear)?;
                remove_if_exists(&self.cred_path(name))
            }
            Protection::Plain => {
                write_atomic(&self.dir, &self.plain_path(name), &clear)?;
                remove_if_exists(&self.cred_path(name))
            }
        }
    }

    /// Supprime un enregistrement (sans erreur s'il est absent).
    pub fn delete(&self, name: &str) -> io::Result<()> {
        Self::check_name(name)?;
        remove_if_exists(&self.plain_path(name))?;
        remove_if_exists(&self.cred_path(name))
    }

    /// Ouvre (et crée au besoin) le fichier de verrou `<name>.lock` pour sérialiser une opération
    /// entre processus (ex. rafraîchissement d'un jeton tournant).
    pub fn lock_file(&self, name: &str) -> io::Result<File> {
        Self::check_name(name)?;
        self.ensure_dir()?;
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(self.dir.join(format!("{name}.lock")))
    }
}

fn read_limited(path: &Path) -> io::Result<Vec<u8>> {
    let f = File::open(path)?;
    let mut buf = Vec::new();
    f.take(MAX_FILE + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_FILE {
        return Err(io::Error::other("fichier d'identifiants trop volumineux"));
    }
    Ok(buf)
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Écriture atomique : temporaire `0600` dans `dir`, fsync, rename, fsync du répertoire.
pub fn write_atomic(dir: &Path, path: &Path, data: &[u8]) -> io::Result<()> {
    let mut tmp = tempfile::Builder::new()
        .prefix(".osmose-")
        .suffix(".tmp")
        .permissions(fs::Permissions::from_mode(0o600))
        .tempfile_in(dir)?;
    tmp.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Exécute `systemd-creds` en passant les données par stdin et en lisant stdout.
fn systemd_creds(program: &Path, args: &[&str], input: &[u8]) -> io::Result<Vec<u8>> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_remove("SYSTEMD_LOG_LEVEL")
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or_else(|| io::Error::other("stdin indisponible"))?;
    let input = input.to_vec();
    // Écriture dans un fil séparé : évite un interblocage si la sortie remplit le tube.
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        return Err(io::Error::other(format!("systemd-creds a échoué ({})", out.status)));
    }
    Ok(out.stdout)
}

/// Sonde (une fois) le chiffrement `systemd-creds --user` : aller-retour sur une donnée factice.
pub fn probe_systemd_creds() -> Protection {
    probe(Path::new(SYSTEMD_CREDS))
}

/// Sonde `program` une seule fois par processus (résultat mémorisé par chemin).
fn probe(program: &Path) -> Protection {
    static PROBES: OnceLock<Mutex<HashMap<PathBuf, Protection>>> = OnceLock::new();
    let probes = PROBES.get_or_init(Default::default);
    if let Some(p) = probes.lock().unwrap_or_else(|e| e.into_inner()).get(program) {
        return *p;
    }
    let result = if program.exists() {
        let sample = b"osmose-probe";
        let ok = systemd_creds(program, &["encrypt", "--user", "--name=osmose-probe", "-", "-"], sample)
            .and_then(|enc| systemd_creds(program, &["decrypt", "--user", "--name=osmose-probe", "-", "-"], &enc))
            .is_ok_and(|dec| dec == sample);
        if ok { Protection::SystemdCreds } else { Protection::Plain }
    } else {
        Protection::Plain
    };
    *probes.lock().unwrap_or_else(|e| e.into_inner()).entry(program.to_path_buf()).or_insert(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn save_load_delete_with_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cfg").join("credentials");
        let store = CredentialStore::at(&dir);
        assert_eq!(store.load_json("chatgpt"), None);
        store.save_json("chatgpt", &json!({"refresh_token": "r1"})).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("chatgpt.json")), 0o600);
        assert_eq!(store.load_json("chatgpt"), Some(json!({"refresh_token": "r1"})));
        store.delete("chatgpt").unwrap();
        assert_eq!(store.load_json("chatgpt"), None);
        store.delete("chatgpt").unwrap(); // idempotent
    }

    #[test]
    fn fixes_lax_directory_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("credentials");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        CredentialStore::at(&dir).save_json("x", &json!(1)).unwrap();
        assert_eq!(mode(&dir), 0o700);
    }

    #[test]
    fn atomic_overwrite_leaves_no_temp_files() {
        let tmp = tempfile::tempdir().unwrap();
        let store = CredentialStore::at(tmp.path());
        for i in 0..50 {
            store.save_json("k", &json!({"n": i, "pad": "x".repeat(i * 100)})).unwrap();
            // Un lecteur concurrent verrait toujours un JSON complet.
            assert_eq!(store.load_json("k").unwrap()["n"], i);
        }
        let names: Vec<_> =
            fs::read_dir(tmp.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(names, vec!["k.json".to_string()]);
        assert_eq!(mode(&tmp.path().join("k.json")), 0o600);
    }

    #[test]
    fn concurrent_writers_never_produce_partial_files() {
        let tmp = tempfile::tempdir().unwrap();
        let store = CredentialStore::at(tmp.path());
        store.save_json("c", &json!({"v": "init"})).unwrap();
        std::thread::scope(|s| {
            for t in 0..4 {
                let store = store.clone();
                s.spawn(move || {
                    for i in 0..25 {
                        store.save_json("c", &json!({"v": format!("{t}-{i}"), "pad": "y".repeat(5000)})).unwrap();
                    }
                });
            }
            let store = store.clone();
            s.spawn(move || {
                for _ in 0..200 {
                    assert!(store.load_json("c").is_some(), "lecture d'un fichier partiel");
                }
            });
        });
    }

    #[test]
    fn rejects_path_traversal_and_bad_names() {
        let tmp = tempfile::tempdir().unwrap();
        let store = CredentialStore::at(tmp.path());
        for bad in ["../x", "a/b", "", "Majuscule", "x.json", &"a".repeat(65)] {
            assert!(store.save_json(bad, &json!(1)).is_err(), "{bad}");
            assert_eq!(store.load_json(bad), None);
            assert!(store.delete(bad).is_err());
        }
    }

    #[test]
    fn invalid_json_reads_as_none() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("bad.json"), b"{pas du json").unwrap();
        assert_eq!(CredentialStore::at(tmp.path()).load_json("bad"), None);
    }

    /// Faux `systemd-creds` : « chiffre » en `ENC:` + base64, refuse tout autre appel, et note ses
    /// arguments (le secret ne doit jamais y figurer). `fail_encrypt` : le chiffrement échoue.
    fn fake_systemd_creds(dir: &Path, fail_encrypt: bool) -> PathBuf {
        let prog = dir.join("systemd-creds");
        let script = format!(
            r#"#!/bin/sh
echo "$@" >> "$(dirname "$0")/calls"
[ "$2" = "--user" ] && [ "$4" = "-" ] && [ "$5" = "-" ] || exit 3
case "$3" in --name=*) ;; *) exit 3 ;; esac
case "$1" in
  encrypt) {} printf 'ENC:'; base64 -w0 ;;
  decrypt) r=$(cat); case "$r" in ENC:*) printf '%s' "${{r#ENC:}}" | base64 -d ;; *) exit 1 ;; esac ;;
  *) exit 2 ;;
esac
"#,
            if fail_encrypt { "[ \"$3\" = --name=osmose-probe ] || exit 1;" } else { "" }
        );
        fs::write(&prog, script).unwrap();
        fs::set_permissions(&prog, fs::Permissions::from_mode(0o755)).unwrap();
        prog
    }

    #[test]
    fn encrypted_store_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let prog = fake_systemd_creds(tmp.path(), false);
        let dir = tmp.path().join("credentials");
        // Ancien fichier en clair : remplacé par la version chiffrée.
        CredentialStore::at(&dir).save_json("chatgpt", &json!({"refresh_token": "ancien"})).unwrap();
        let store = CredentialStore::encrypted_at(&dir, &prog);
        assert_eq!(store.protection(), Protection::SystemdCreds);
        let secret = json!({"refresh_token": "rt-tres-secret"});
        store.save_json("chatgpt", &secret).unwrap();
        let cred = dir.join("chatgpt.cred");
        assert_eq!(mode(&cred), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert!(!dir.join("chatgpt.json").exists());
        let raw = fs::read_to_string(&cred).unwrap();
        assert!(raw.starts_with("ENC:") && !raw.contains("rt-tres-secret"));
        assert_eq!(store.load_json("chatgpt"), Some(secret));
        assert!(store.modified("chatgpt").is_some());
        // Le secret passe par stdin/stdout, jamais par les arguments.
        let calls = fs::read_to_string(tmp.path().join("calls")).unwrap();
        assert!(
            calls.contains("encrypt --user --name=chatgpt - -") && calls.contains("decrypt --user --name=chatgpt - -")
        );
        assert!(!calls.contains("secret") && !calls.contains("ancien"));
        // Déchiffrement impossible (fichier altéré) : enregistrement ignoré.
        fs::write(&cred, "altéré").unwrap();
        assert_eq!(store.load_json("chatgpt"), None);
        store.delete("chatgpt").unwrap();
        assert!(!cred.exists());
    }

    #[test]
    fn encryption_failures_fall_back_to_private_plain_files() {
        // Sonde négative (programme absent) : JSON en clair 0600.
        let tmp = tempfile::tempdir().unwrap();
        let store = CredentialStore::encrypted_at(tmp.path().join("a"), tmp.path().join("absent"));
        assert_eq!(store.protection(), Protection::Plain);
        store.save_json("k", &json!({"v": 1})).unwrap();
        assert_eq!(mode(&tmp.path().join("a/k.json")), 0o600);
        // Sonde positive mais chiffrement refusé ensuite : repli en clair, sans fichier .cred.
        let prog = fake_systemd_creds(tmp.path(), true);
        let store = CredentialStore::encrypted_at(tmp.path().join("b"), &prog);
        assert_eq!(store.protection(), Protection::SystemdCreds);
        store.save_json("k", &json!({"v": 2})).unwrap();
        assert!(!tmp.path().join("b/k.cred").exists());
        assert_eq!(mode(&tmp.path().join("b/k.json")), 0o600);
        assert_eq!(store.load_json("k"), Some(json!({"v": 2})));
    }

    #[test]
    fn lock_file_is_private() {
        let tmp = tempfile::tempdir().unwrap();
        let store = CredentialStore::at(tmp.path().join("d"));
        let _f = store.lock_file("chatgpt").unwrap();
        assert_eq!(mode(&tmp.path().join("d/chatgpt.lock")), 0o600);
    }
}
