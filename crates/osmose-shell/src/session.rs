//! Actions sur la session graphique : terminal de connexion, déconnexion, enregistrement
//! d'un fichier confidentiel. Aucun shell : programmes absolus et arguments séparés.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

/// Terminaux essayés, dans l'ordre.
pub const TERMINALS: &[&str] = &["/usr/bin/lxterminal", "/usr/bin/x-terminal-emulator", "/usr/bin/xterm"];
pub const LOGINCTL: &str = "/usr/bin/loginctl";
pub const OPENBOX: &str = "/usr/bin/openbox";

/// Programme de la commande de connexion : nom simple (cherché dans le `PATH` du terminal)
/// ou chemin absolu, sans caractère de contrôle.
fn valid_program(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 256
        && !p.starts_with('-')
        && p.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c))
}

/// Arguments pour ouvrir `command` (renvoyée par `StartLogin`) dans un terminal :
/// `lxterminal -e <programme> <args…>` (chaque argument séparé).
pub fn terminal_argv(terminal: &Path, command: &[String]) -> Option<Vec<OsString>> {
    let (prog, rest) = command.split_first()?;
    if !valid_program(prog) || command.len() > 32 || command.iter().any(|a| a.chars().any(char::is_control)) {
        return None;
    }
    let mut v: Vec<OsString> = vec![terminal.as_os_str().to_os_string()];
    let name = terminal.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name == "lxterminal" {
        v.push("--title=Connexion du compte IA".into());
    }
    v.push("-e".into());
    v.push(prog.into());
    v.extend(rest.iter().map(OsString::from));
    Some(v)
}

fn first_existing(paths: &[&str]) -> Option<PathBuf> {
    paths.iter().map(PathBuf::from).find(|p| p.is_file())
}

/// Lance la commande de connexion dans un terminal (détaché).
pub fn open_terminal(command: &[String]) -> Result<(), String> {
    let term = first_existing(TERMINALS).ok_or("Aucun terminal n'est installé (lxterminal).")?;
    let argv = terminal_argv(&term, command).ok_or("Commande de connexion invalide.")?;
    Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Impossible d'ouvrir le terminal : {e}"))
}

/// Commande de fermeture de la session graphique.
pub fn logout_argv(session_id: Option<&str>) -> Vec<OsString> {
    match session_id.filter(|s| !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric())) {
        Some(id) => vec![LOGINCTL.into(), "terminate-session".into(), id.into()],
        None => vec![OPENBOX.into(), "--exit".into()],
    }
}

/// Ferme la session graphique (« Se déconnecter »).
pub fn logout() -> Result<(), String> {
    let sid = std::env::var("XDG_SESSION_ID").ok();
    let argv = logout_argv(sid.as_deref());
    let status = Command::new(&argv[0]).args(&argv[1..]).stdin(Stdio::null()).status();
    match status {
        Ok(s) if s.success() => Ok(()),
        _ => {
            // Repli : quitter le gestionnaire de fenêtres termine la session xrdp.
            Command::new(OPENBOX)
                .arg("--exit")
                .status()
                .map_err(|e| format!("Déconnexion impossible : {e}"))
                .map(|_| ())
        }
    }
}

/// Indicateur « fenêtre Vous utilisez votre forfait ChatGPT déjà vue » (fichier vide 0600).
pub const PLAN_INTRO_SEEN: &str = "chatgpt-plan-intro-seen";

/// Chemin de l'indicateur, sous `~/.local/state/osmose`.
pub fn plan_intro_file() -> PathBuf {
    osmose_proto::paths::user_state_dir().join(PLAN_INTRO_SEEN)
}

/// La fenêtre a-t-elle déjà été vue ? Toute entrée existante compte (même un lien : il n'est
/// jamais suivi).
pub fn plan_intro_seen(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Enregistre l'indicateur : dossier créé en 0700 au besoin, fichier écrit en 0600 dans un
/// temporaire exclusif, synchronisé puis renommé (atomique ; un éventuel lien à cet
/// emplacement est remplacé, jamais suivi).
pub fn mark_plan_intro_seen(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = path.parent().filter(|d| d.is_absolute()).ok_or("Dossier d'état introuvable.")?;
    let name = path.file_name().and_then(|n| n.to_str()).ok_or("Nom de fichier invalide.")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("{} : {e}", dir.display()))?;
    let (tmp, file) = create_temp(dir, name).map_err(|e| format!("Écriture impossible : {e}"))?;
    let result = (|| -> io::Result<()> {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)?;
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|e| format!("Écriture impossible ({}) : {e}", path.display()))
}

/// Compteur des noms de fichiers temporaires.
static TMP_COUNTER: AtomicU32 = AtomicU32::new(0);

/// Crée un fichier temporaire caché, exclusif et privé (0600) dans `dir`.
fn create_temp(dir: &Path, filename: &str) -> io::Result<(PathBuf, File)> {
    for _ in 0..16 {
        let tmp =
            dir.join(format!(".{filename}.{}.{}.tmp", std::process::id(), TMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "fichier temporaire indisponible"))
}

/// Publie `tmp` sous `dest` par un lien dur (échoue si `dest` existe), puis retire `tmp`.
fn publish_by_link(tmp: &Path, dest: &Path) -> io::Result<()> {
    std::fs::hard_link(tmp, dest)?;
    let _ = std::fs::remove_file(tmp);
    Ok(())
}

/// Publie `tmp` sous `dest` de façon atomique **sans jamais remplacer** un fichier existant
/// (`AlreadyExists` dans ce cas) : `renameat2(RENAME_NOREPLACE)`, ou un lien dur sur un
/// système de fichiers qui ne connaît pas ce drapeau.
fn publish_noreplace(tmp: &Path, dest: &Path) -> io::Result<()> {
    use nix::errno::Errno;
    use nix::fcntl::{AT_FDCWD, RenameFlags, renameat2};
    match renameat2(AT_FDCWD, tmp, AT_FDCWD, dest, RenameFlags::RENAME_NOREPLACE) {
        Ok(()) => Ok(()),
        Err(Errno::EINVAL | Errno::ENOSYS | Errno::EOPNOTSUPP) => publish_by_link(tmp, dest),
        Err(e) => Err(io::Error::from(e)),
    }
}

/// Sous-dossier (de la configuration d'Osmose) des configurations d'appareils enregistrées.
pub const DEVICES_SUBDIR: &str = "appareils";

/// Dossier privé (0700) où enregistrer les configurations d'appareils (clés WireGuard) :
/// `<config>/appareils`, jamais à la racine du dossier personnel (lue par de nombreux
/// programmes). Créé s'il manque ; refusé s'il n'est pas un vrai répertoire à soi, ou s'il est
/// accessible à d'autres (droits resserrés à 0700).
pub fn devices_dir(config: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if !config.is_absolute() {
        return Err("Dossier de configuration introuvable.".into());
    }
    let dir = config.join(DEVICES_SUBDIR);
    let err = |e: io::Error| format!("Dossier {} indisponible : {e}", dir.display());
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(config).map_err(err)?;
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(err(e)),
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(err)?;
    if !meta.is_dir() || meta.uid() != nix::unistd::getuid().as_raw() {
        return Err(format!("{} n'est pas un dossier privé ordinaire : rien n'a été enregistré.", dir.display()));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(err)?;
    }
    Ok(dir)
}

/// Enregistre un contenu confidentiel dans `dir/filename` (0600), de façon atomique : écrit
/// et synchronise d'abord un fichier temporaire caché, puis le publie sans écraser de
/// fichier existant (un suffixe numérique est ajouté si besoin) et synchronise le dossier.
/// En cas d'échec, aucun fichier partiel ne reste. Renvoie le chemin écrit.
pub fn save_private(dir: &Path, filename: &str, content: &str) -> Result<PathBuf, String> {
    save_private_with(dir, filename, |f| f.write_all(content.as_bytes()))
}

fn save_private_with(
    dir: &Path,
    filename: &str,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<PathBuf, String> {
    let filename = crate::model::safe_filename(filename).ok_or("Nom de fichier invalide.")?;
    let (stem, ext) = match filename.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (filename.clone(), String::new()),
    };
    let (tmp, mut file) = create_temp(dir, &filename).map_err(|e| format!("Écriture impossible : {e}"))?;
    let result = (|| -> Result<PathBuf, String> {
        let io_err = |e: io::Error| format!("Écriture impossible : {e}");
        write(&mut file).map_err(io_err)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(io_err)?;
        file.sync_all().map_err(io_err)?;
        drop(file);
        for i in 0..100 {
            let name = if i == 0 { filename.clone() } else { format!("{stem}-{i}{ext}") };
            let path = dir.join(&name);
            match publish_noreplace(&tmp, &path) {
                Ok(()) => {
                    if let Ok(d) = File::open(dir) {
                        let _ = d.sync_all();
                    }
                    return Ok(path);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("Écriture impossible ({}) : {e}", path.display())),
            }
        }
        Err("Trop de fichiers portant ce nom.".into())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn terminal_arguments_are_separate() {
        let a = terminal_argv(Path::new("/usr/bin/lxterminal"), &s(&["claude", "auth", "login"])).unwrap();
        assert_eq!(a, ["/usr/bin/lxterminal", "--title=Connexion du compte IA", "-e", "claude", "auth", "login"]);
        let a =
            terminal_argv(Path::new("/usr/bin/xterm"), &s(&["/usr/bin/ant", "auth", "login", "--no-browser"])).unwrap();
        assert_eq!(a, ["/usr/bin/xterm", "-e", "/usr/bin/ant", "auth", "login", "--no-browser"]);
        // Un argument avec espaces reste un seul argument.
        let a = terminal_argv(Path::new("/usr/bin/xterm"), &s(&["claude", "a b; rm -rf ~"])).unwrap();
        assert_eq!(a.last().unwrap(), "a b; rm -rf ~");
        assert!(terminal_argv(Path::new("/usr/bin/xterm"), &[]).is_none());
        assert!(terminal_argv(Path::new("/usr/bin/xterm"), &s(&["sh -c x"])).is_none());
        assert!(terminal_argv(Path::new("/usr/bin/xterm"), &s(&["--help"])).is_none());
        assert!(terminal_argv(Path::new("/usr/bin/xterm"), &s(&["claude", "x\ny"])).is_none());
    }

    #[test]
    fn logout_command() {
        assert_eq!(logout_argv(Some("c2")), ["/usr/bin/loginctl", "terminate-session", "c2"]);
        assert_eq!(logout_argv(Some("2; reboot")), ["/usr/bin/openbox", "--exit"]);
        assert_eq!(logout_argv(None), ["/usr/bin/openbox", "--exit"]);
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn private_files_are_0600_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        // Fichier de l'utilisateur déjà présent : jamais remplacé.
        std::fs::write(dir.path().join("osmose-laptop.conf"), "à moi").unwrap();
        let p1 = save_private(dir.path(), "osmose-laptop.conf", "secret1").unwrap();
        let p2 = save_private(dir.path(), "osmose-laptop.conf", "secret2").unwrap();
        assert!(p1.ends_with("osmose-laptop-1.conf"));
        assert!(p2.ends_with("osmose-laptop-2.conf"));
        assert_eq!(std::fs::read_to_string(dir.path().join("osmose-laptop.conf")).unwrap(), "à moi");
        assert_eq!(std::fs::read_to_string(&p1).unwrap(), "secret1");
        assert_eq!(std::fs::read_to_string(&p2).unwrap(), "secret2");
        for p in [&p1, &p2] {
            assert_eq!(std::fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let p3 = save_private(dir.path(), "README", "x").unwrap();
        assert!(p3.ends_with("README"));
        assert!(save_private(dir.path(), "../x.conf", "x").is_err());
        // Aucun fichier temporaire ne reste.
        assert_eq!(names(dir.path()), ["README", "osmose-laptop-1.conf", "osmose-laptop-2.conf", "osmose-laptop.conf"]);
    }

    #[test]
    fn device_configs_go_to_a_private_config_subdir() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("home/.config/osmose");
        let d = devices_dir(&config).unwrap();
        assert_eq!(d, config.join("appareils"));
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        let p = save_private(&d, "osmose-telephone.conf", "[Interface]\nPrivateKey = e2e\n").unwrap();
        assert!(p.starts_with(&config) && !p.starts_with(dir.path().join("home/osmose-telephone.conf")));
        // Droits trop larges : resserrés.
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        devices_dir(&config).unwrap();
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        // Lien symbolique à la place du dossier : refusé, jamais suivi.
        let other = dir.path().join("other");
        std::fs::create_dir_all(other.join("osmose")).unwrap();
        std::os::unix::fs::symlink(dir.path(), other.join("osmose/appareils")).unwrap();
        assert!(devices_dir(&other.join("osmose")).unwrap_err().contains("privé"));
        assert!(devices_dir(Path::new("relatif")).is_err());
    }

    #[test]
    fn failed_write_leaves_no_partial_secret() {
        // Ex. disque plein au milieu de l'écriture : ni fichier final tronqué, ni temporaire.
        let dir = tempfile::tempdir().unwrap();
        let r = save_private_with(dir.path(), "osmose-laptop.conf", |f| {
            f.write_all(b"[Interface]\nPrivateKey = AAAA")?;
            Err(io::Error::other("disque plein"))
        });
        assert!(r.unwrap_err().contains("disque plein"));
        assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
        // L'essai suivant reprend le nom de base.
        let p = save_private(dir.path(), "osmose-laptop.conf", "ok").unwrap();
        assert!(p.ends_with("osmose-laptop.conf"));
        // Dossier inaccessible : erreur française, rien de créé.
        assert!(
            save_private(&dir.path().join("absent"), "a.conf", "x").unwrap_err().starts_with("Écriture impossible")
        );
    }

    #[test]
    fn plan_intro_flag_is_private_and_atomic() {
        let dir = tempfile::tempdir().unwrap();
        // Dossier d'état absent : créé en 0700.
        let state = dir.path().join("state/osmose");
        let flag = state.join(PLAN_INTRO_SEEN);
        assert!(!plan_intro_seen(&flag));
        mark_plan_intro_seen(&flag).unwrap();
        assert!(plan_intro_seen(&flag));
        assert_eq!(std::fs::metadata(&flag).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&state).unwrap().permissions().mode() & 0o777, 0o700);
        // Deuxième enregistrement : sans erreur, sans temporaire restant.
        mark_plan_intro_seen(&flag).unwrap();
        assert_eq!(names(&state), [PLAN_INTRO_SEEN]);
        // Un lien symbolique à cet emplacement est remplacé, sa cible n'est pas touchée.
        let target = dir.path().join("cible");
        std::fs::write(&target, "intact").unwrap();
        std::fs::remove_file(&flag).unwrap();
        std::os::unix::fs::symlink(&target, &flag).unwrap();
        assert!(plan_intro_seen(&flag), "toute entrée compte comme vue");
        mark_plan_intro_seen(&flag).unwrap();
        assert!(!std::fs::symlink_metadata(&flag).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "intact");
        // Chemin relatif ou dossier impossible : erreur française, pas de panique.
        assert!(mark_plan_intro_seen(Path::new("relatif")).is_err());
        let blocker = dir.path().join("fichier");
        std::fs::write(&blocker, "x").unwrap();
        assert!(mark_plan_intro_seen(&blocker.join("osmose").join(PLAN_INTRO_SEEN)).is_err());
        assert!(plan_intro_file().ends_with("osmose/chatgpt-plan-intro-seen"));
    }

    #[test]
    fn publication_never_replaces_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let (tmp, dest) = (dir.path().join(".t"), dir.path().join("d.conf"));
        std::fs::write(&dest, "ancien").unwrap();
        for publish in [publish_noreplace, publish_by_link] {
            std::fs::write(&tmp, "nouveau").unwrap();
            let e = publish(&tmp, &dest).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read_to_string(&dest).unwrap(), "ancien");
            let fresh = dir.path().join("f.conf");
            publish(&tmp, &fresh).unwrap();
            assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "nouveau");
            assert!(!tmp.exists(), "le temporaire est publié, pas copié");
            std::fs::remove_file(fresh).unwrap();
        }
    }
}
