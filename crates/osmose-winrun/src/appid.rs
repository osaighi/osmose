//! Identifiant d'application (nom du préfixe Wine) dérivé du nom de l'exécutable.
//!
//! L'identifiant est **stable** : le même fichier donne toujours le même identifiant, donc le
//! même préfixe et la même recette. Il respecte `osmose_proto::broker::APP_ID_RE`
//! (minuscules ASCII, chiffres, tirets).
//!
//! Le nom d'un fichier (ou le nom de produit de sa ressource de version) se choisit librement :
//! il ne suffit pas pour entrer dans le préfixe d'une autre application. Le premier programme
//! qui utilise un identifiant l'enregistre avec son empreinte SHA-256 complète
//! (`<préfixes>/.ids/<app_id>`, création exclusive, hors de portée du bac à sable) ; un autre
//! fichier qui revendique le même nom reçoit un identifiant à empreinte (`notepadplusplus-1a2b3c4d`),
//! donc un autre préfixe. Un préfixe existant sans enregistrement (version précédente
//! d'osmose-winrun) n'est jamais adopté par un fichier qu'on ne peut pas relier à lui.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use osmose_proto::broker::APP_ID_RE;
use sha2::{Digest, Sha256};

/// Longueur maximale produite par [`slug_from_stem`]. Plus courte que la limite de
/// `APP_ID_RE` (64) pour que la conversation de diagnostic `wine-<app_id>` reste
/// sous la limite de 64 caractères d'osmosed.
pub const MAX_SLUG: usize = 48;

/// Préfixe de l'identifiant de conversation du diagnostic IA.
pub const CONVERSATION_PREFIX: &str = "wine-";

/// Identifiant valide selon le contrat partagé ?
pub fn is_valid(app_id: &str) -> bool {
    APP_ID_RE.is_match(app_id)
}

/// Translittération minimale des lettres accentuées courantes (français surtout).
fn fold(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => "a",
        'ç' | 'Ç' => "c",
        'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' | 'Ê' | 'Ë' => "e",
        'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => "i",
        'ñ' | 'Ñ' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => "o",
        'ù' | 'ú' | 'û' | 'ü' | 'Ù' | 'Ú' | 'Û' | 'Ü' => "u",
        'ý' | 'ÿ' | 'Ý' => "y",
        'œ' | 'Œ' => "oe",
        'æ' | 'Æ' => "ae",
        'ß' => "ss",
        '+' => "plus",
        _ => return None,
    })
}

/// Identifiant à partir d'un nom de fichier sans extension (`Notepad++ Setup` → `notepadplusplus-setup`).
pub fn slug_from_stem(stem: &str) -> String {
    let mut out = String::with_capacity(stem.len());
    let mut pending_dash = false;
    for c in stem.chars() {
        let piece: Option<String> = if c.is_ascii_alphanumeric() {
            Some(c.to_ascii_lowercase().to_string())
        } else {
            fold(c).map(str::to_string)
        };
        match piece {
            Some(p) => {
                if pending_dash && !out.is_empty() {
                    out.push('-');
                }
                pending_dash = false;
                out.push_str(&p);
            }
            None => pending_dash = true,
        }
    }
    if out.len() > MAX_SLUG {
        out.truncate(MAX_SLUG);
        while out.ends_with('-') {
            out.pop();
        }
    }
    if out.is_empty() {
        // Nom sans aucun caractère latin (ex. « 日本語.exe ») : empreinte stable du nom.
        let digest = Sha256::digest(stem.as_bytes());
        let hex: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
        out = format!("app-{hex}");
    }
    debug_assert!(is_valid(&out), "slug invalide : {out}");
    out
}

/// Mots qui ne désignent pas un produit : noms d'installeurs, de lanceurs, d'architectures,
/// de langues ou de variantes (`setup`, `install`, `x64`, `win32`, `fr`, `portable`…).
const GENERIC_WORDS: &[&str] = &[
    "setup",
    "install",
    "installer",
    "instal",
    "inst",
    "installation",
    "unins",
    "uninst",
    "uninstall",
    "uninstaller",
    "autorun",
    "autoplay",
    "launcher",
    "launch",
    "start",
    "run",
    "app",
    "application",
    "main",
    "game",
    "program",
    "programme",
    "update",
    "updater",
    "bootstrap",
    "bootstrapper",
    "client",
    "package",
    "default",
    "x",
    "amd",
    "arm",
    "i",
    "win",
    "windows",
    "bit",
    "32bit",
    "64bit",
    "full",
    "offline",
    "online",
    "web",
    "portable",
    "en",
    "us",
    "fr",
    "de",
    "multi",
    "multilingual",
    "release",
    "final",
    "v",
];

/// Préfixes de nom d'un désinstalleur (`unins000.exe`, `uninstall.exe`).
const UNINSTALL_WORDS: &[&str] = &["unins", "uninst", "uninstal", "uninstall", "uninstaller"];

fn token_in(token: &str, words: &[&str]) -> bool {
    let base = token.trim_end_matches(|c: char| c.is_ascii_digit());
    base.is_empty() || words.contains(&base) || words.contains(&token)
}

/// Identifiant générique (ex. `setup`, `setup-x64`, `install-1`, `game`) : il ne désigne pas
/// un produit, et deux programmes différents porteraient le même nom.
pub fn is_generic(slug: &str) -> bool {
    slug.split('-').all(|t| token_in(t, GENERIC_WORDS))
}

/// Programme de désinstallation (`unins000`, `uninstall`…) ?
pub fn is_uninstaller(slug: &str) -> bool {
    slug.split('-').any(|t| !t.is_empty() && !t.bytes().all(|b| b.is_ascii_digit()) && token_in(t, UNINSTALL_WORDS))
}

/// `slug` suivi de `fp`, début de l'empreinte du fichier (`setup-1a2b3c4d`), dans la limite
/// de [`MAX_SLUG`] : deux installeurs différents au même nom diffèrent, le même installeur
/// relancé (même à un autre endroit) garde le même identifiant.
pub fn with_suffix(slug: &str, fp: &str) -> String {
    let mut base: String = slug.chars().take(MAX_SLUG - fp.len() - 1).collect();
    while base.ends_with('-') {
        base.pop();
    }
    let id = if base.is_empty() { format!("app-{fp}") } else { format!("{base}-{fp}") };
    debug_assert!(is_valid(&id), "identifiant invalide : {id}");
    id
}

/// Répertoire (sous la racine des préfixes) des enregistrements d'identité.
pub const IDS_DIR: &str = ".ids";
/// Taille maximale d'un enregistrement (une empreinte par ligne).
const MAX_RECORD: u64 = 64 * 1024;

/// Empreinte SHA-256 complète d'un fichier (hexadécimal minuscule).
pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Empreintes enregistrées pour `app_id` (`None` : pas d'enregistrement). Un enregistrement
/// illisible ou qui n'est pas un fichier ordinaire compte comme un enregistrement vide : il
/// n'accorde rien.
fn recorded(ids: &Path, app_id: &str) -> Result<Option<Vec<String>>, String> {
    let path = ids.join(app_id);
    let f = OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC).open(&path);
    let f = match f {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Ok(Some(Vec::new())),
    };
    if !f.metadata().map(|m| m.is_file()).unwrap_or(false) {
        return Ok(Some(Vec::new()));
    }
    let mut text = String::new();
    if f.take(MAX_RECORD).read_to_string(&mut text).is_err() {
        return Ok(Some(Vec::new()));
    }
    Ok(Some(text.lines().map(str::trim).filter(|l| valid_hash(l)).map(str::to_string).collect()))
}

/// Revendique `app_id` pour le programme d'empreinte `hash` : `Ok(true)` si l'identifiant est
/// à lui (déjà enregistré pour cette empreinte, ou libre et enregistré maintenant), `Ok(false)`
/// s'il appartient à un autre programme ou à un préfixe existant non enregistré.
pub fn claim(prefixes: &Path, app_id: &str, hash: &str) -> Result<bool, String> {
    if !is_valid(app_id) || !valid_hash(hash) {
        return Err(format!("Identifiant d'application invalide : « {app_id} »."));
    }
    let ids = prefixes.join(IDS_DIR);
    let fail = |e: std::io::Error| format!("Registre des applications Windows indisponible ({}) : {e}.", ids.display());
    crate::fsutil::ensure_private_dir(prefixes, 0o700).map_err(fail)?;
    crate::fsutil::ensure_private_dir(&ids, 0o700).map_err(fail)?;
    match std::fs::symlink_metadata(&ids) {
        Ok(m) if m.is_dir() => {}
        _ => {
            return Err(format!(
                "Registre des applications Windows refusé : {} n'est pas un répertoire.",
                ids.display()
            ));
        }
    }
    for _ in 0..2 {
        if let Some(hashes) = recorded(&ids, app_id)? {
            return Ok(hashes.iter().any(|h| h == hash));
        }
        // Préfixe créé avant les enregistrements : on ne sait pas quel programme l'a créé.
        if std::fs::symlink_metadata(prefixes.join(app_id)).is_ok() {
            return Ok(false);
        }
        let created = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
            .open(ids.join(app_id));
        match created {
            Ok(mut f) => {
                f.write_all(format!("{hash}\n").as_bytes()).and_then(|_| f.sync_all()).map_err(fail)?;
                return Ok(true);
            }
            // Revendiqué au même moment par une autre exécution : relu.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(fail(e)),
        }
    }
    Ok(false)
}

/// Identifiant à partir du chemin de l'exécutable (nom du fichier sans extension).
pub fn slug_from_path(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    slug_from_stem(&stem)
}

/// Nom lisible (nom du fichier sans extension), borné et sans caractère de contrôle.
pub fn display_name(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let clean: String = stem.chars().filter(|c| !c.is_control()).take(80).collect();
    if clean.trim().is_empty() { "Application Windows".to_string() } else { clean.trim().to_string() }
}

/// Nom lisible d'un programme au nom générique : `setup (Mon Jeu v1.2)` d'après le dossier
/// qui le contient.
pub fn generic_display_name(path: &Path) -> String {
    let base = display_name(path);
    let parent =
        path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let parent: String = parent.chars().filter(|c| !c.is_control()).take(60).collect();
    let parent = parent.trim();
    if parent.is_empty() { base } else { format!("{base} ({parent})") }
}

/// Identifiant de conversation du diagnostic (`wine-<app_id>`, 64 caractères max).
pub fn conversation_id(app_id: &str) -> String {
    let mut id = format!("{CONVERSATION_PREFIX}{app_id}");
    id.truncate(64);
    while id.ends_with('-') {
        id.pop();
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn slugs_are_stable_and_valid() {
        let cases = [
            ("Notepad++ Setup", "notepadplusplus-setup"),
            ("npp.8.6.Installer.x64", "npp-8-6-installer-x64"),
            ("  --Setup (1)--  ", "setup-1"),
            ("Éditeur Photo Été", "editeur-photo-ete"),
            ("UPPER_lower", "upper-lower"),
            ("7zip", "7zip"),
            ("a", "a"),
            ("Œuvre_Complète", "oeuvre-complete"),
        ];
        for (stem, want) in cases {
            let got = slug_from_stem(stem);
            assert_eq!(got, want, "{stem}");
            assert!(is_valid(&got), "{got}");
            assert_eq!(slug_from_stem(stem), got, "stable");
        }
    }

    #[test]
    fn non_latin_and_empty_names_get_a_hash() {
        let a = slug_from_stem("日本語");
        let b = slug_from_stem("中文");
        assert!(a.starts_with("app-") && a.len() == 12, "{a}");
        assert_ne!(a, b);
        assert_eq!(a, slug_from_stem("日本語"));
        assert!(is_valid(&a));
        assert!(is_valid(&slug_from_stem("")));
        assert!(is_valid(&slug_from_stem("---")));
    }

    #[test]
    fn long_names_are_truncated_without_trailing_dash() {
        let stem = format!("{}-{}", "a".repeat(47), "bbbb");
        let s = slug_from_stem(&stem);
        assert!(s.len() <= MAX_SLUG);
        assert!(!s.ends_with('-'));
        assert!(is_valid(&s));
        let conv = conversation_id(&s);
        assert!(conv.len() <= 64 && conv.starts_with("wine-"));
        // Même un identifiant de 64 caractères donne une conversation valide.
        let conv = conversation_id(&"x".repeat(64));
        assert_eq!(conv.len(), 64);
    }

    #[test]
    fn from_path_uses_file_stem() {
        assert_eq!(slug_from_path(Path::new("/home/u/Downloads/My App.EXE")), "my-app");
        assert_eq!(slug_from_path(Path::new("/x/setup.tar.exe")), "setup-tar");
        assert_eq!(display_name(Path::new("/x/Notepad++ 8.6.exe")), "Notepad++ 8.6");
        assert_eq!(display_name(Path::new("/x/.exe")), ".exe".trim_start_matches('/'));
    }

    #[test]
    fn generic_names_are_detected() {
        for g in [
            "setup",
            "install",
            "installer",
            "setup-x64",
            "setup64",
            "setup-1",
            "install-x86-64",
            "game",
            "launcher",
            "autorun",
            "unins000",
            "setup-win32",
            "setup-fr-full",
            "app",
            "setup-v2",
            "installer-64bit",
            "x64",
        ] {
            assert!(is_generic(g), "{g}");
        }
        for p in [
            "notepad",
            "notepadplusplus-setup",
            "npp-8-6-installer-x64",
            "7zip",
            "mon-jeu",
            "vlc-3-0-20-win64",
            "gimp-setup",
            "app-1a2b3c4d",
            "steamsetup",
        ] {
            assert!(!is_generic(p), "{p}");
        }
        assert!(is_uninstaller("unins000") && is_uninstaller("uninstall") && is_uninstaller("app-uninstaller"));
        assert!(!is_uninstaller("notepad") && !is_uninstaller("setup") && !is_uninstaller("unix-tools"));
    }

    #[test]
    fn fingerprints_distinguish_files_not_paths() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) =
            (dir.path().join("a/setup.exe"), dir.path().join("b/setup.exe"), dir.path().join("c/setup.exe"));
        for (p, data) in [(&a, &b"MZ one"[..]), (&b, &b"MZ two"[..]), (&c, &b"MZ one"[..])] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, data).unwrap();
        }
        let fp = |p: &Path| with_suffix("setup", &file_sha256(p).unwrap()[..8]);
        let (ia, ib, ic) = (fp(&a), fp(&b), fp(&c));
        assert_ne!(ia, ib, "deux installeurs différents");
        assert_eq!(ia, ic, "même fichier ailleurs : même identifiant");
        assert!(ia.starts_with("setup-") && ia.len() == "setup-".len() + 8 && is_valid(&ia), "{ia}");
        // Identifiant long : borné, valide.
        let long = with_suffix(&format!("{}-x", "a".repeat(60)), "0123abcd");
        assert!(long.len() <= MAX_SLUG && is_valid(&long), "{long}");
        assert_eq!(with_suffix("", "0123abcd"), "app-0123abcd");
        assert!(file_sha256(&dir.path().join("absent.exe")).is_err());
        assert_eq!(generic_display_name(Path::new("/media/cdrom/Mon Jeu v1.2/setup.exe")), "setup (Mon Jeu v1.2)");
        assert_eq!(generic_display_name(Path::new("setup.exe")), "setup");
    }

    #[test]
    fn identities_are_claimed_once_by_content() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wine");
        let (a, b) = (dir.path().join("a.exe"), dir.path().join("b.exe"));
        std::fs::write(&a, b"MZ vrai").unwrap();
        std::fs::write(&b, b"MZ imposteur").unwrap();
        let (ha, hb) = (file_sha256(&a).unwrap(), file_sha256(&b).unwrap());
        assert_eq!(ha.len(), 64);
        assert_ne!(ha, hb);
        assert!(claim(&root, "notepadplusplus", &ha).unwrap(), "libre : revendiqué");
        assert!(claim(&root, "notepadplusplus", &ha).unwrap(), "même contenu : accordé");
        assert!(!claim(&root, "notepadplusplus", &hb).unwrap(), "autre contenu : refusé");
        let rec = root.join(IDS_DIR).join("notepadplusplus");
        assert_eq!(std::fs::read_to_string(&rec).unwrap(), format!("{ha}\n"));
        assert_eq!(std::fs::metadata(&rec).unwrap().permissions().mode() & 0o777, 0o600);
        // Préfixe existant sans enregistrement : jamais adopté.
        std::fs::create_dir_all(root.join("ancien")).unwrap();
        assert!(!claim(&root, "ancien", &ha).unwrap());
        assert!(!root.join(IDS_DIR).join("ancien").exists());
        // Enregistrement remplacé par un lien ou illisible : n'accorde rien.
        std::os::unix::fs::symlink(&rec, root.join(IDS_DIR).join("lien")).unwrap();
        assert!(!claim(&root, "lien", &ha).unwrap());
        std::fs::write(root.join(IDS_DIR).join("vide"), "pas une empreinte\n").unwrap();
        assert!(!claim(&root, "vide", &ha).unwrap());
        assert!(claim(&root, "../x", &ha).is_err() && claim(&root, "x", "ABC").is_err());
        assert_eq!(with_suffix("notepadplusplus", &hb[..8]), format!("notepadplusplus-{}", &hb[..8]));
    }

    #[test]
    fn validity_matches_contract() {
        assert!(is_valid("notepad-plus-plus"));
        assert!(!is_valid("-x"));
        assert!(!is_valid("../etc"));
        assert!(!is_valid("Upper"));
        assert!(!is_valid(""));
        assert!(!is_valid(&"a".repeat(65)));
    }
}
