//! Chemins, binaires et persistance (réglages IA, profil).
//!
//! Tous les binaires sont appelés par chemin absolu, avec des arguments séparés
//! (jamais de shell). Les fichiers sont écrits atomiquement (temporaire `0600` dans le
//! même répertoire, `fsync`, `rename`, `fsync` du répertoire).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use osmose_proto::assistant::AiSettings;
use osmose_proto::paths;
use osmose_proto::profile::{MAX_NOTES, Profile};

/// Script d'application des préférences du bureau (paquet `osmose`).
pub const APPLY_DESKTOP: &str = "/usr/libexec/osmose/apply-desktop";
pub const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";
pub const GTK_LAUNCH: &str = "/usr/bin/gtk-launch";
pub const APT_CACHE: &str = "/usr/bin/apt-cache";

/// Délai maximal d'attente d'une confirmation (au-delà : refus).
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Durée de validité d'un jeton de confirmation.
pub const TOKEN_TTL: Duration = Duration::from_secs(10 * 60);
/// Nombre de messages conservés par conversation (coupé aux tours utilisateur).
pub const MAX_HISTORY: usize = 40;
/// Nombre de conversations gardées en mémoire.
pub const MAX_CONVERSATIONS: usize = 16;
/// Taille maximale d'une demande (octets).
pub const MAX_PROMPT: usize = 32 * 1024;

/// Configuration de l'agent (chemins injectables pour les tests).
#[derive(Debug, Clone)]
pub struct Config {
    pub settings_file: PathBuf,
    pub profile_file: PathBuf,
    pub home: PathBuf,
    pub apply_desktop: PathBuf,
    pub systemd_run: PathBuf,
    pub gtk_launch: PathBuf,
    pub apt_cache: PathBuf,
    pub winrun: PathBuf,
    /// Répertoires `applications` par priorité croissante (le dernier l'emporte).
    pub app_dirs: Vec<PathBuf>,
    pub wine_prefixes: PathBuf,
    pub wine_recipes: PathBuf,
    pub confirm_timeout: Duration,
    pub token_ttl: Duration,
    pub max_history: usize,
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| PathBuf::from("/"))
}

fn user_data_home() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME").map(PathBuf::from) {
        Some(p) if p.is_absolute() => p,
        _ => home_dir().join(".local/share"),
    }
}

impl Config {
    /// Configuration de production pour l'utilisateur courant.
    pub fn user_default() -> Self {
        Self {
            settings_file: paths::ai_settings_file(),
            profile_file: paths::profile_file(),
            home: home_dir(),
            apply_desktop: APPLY_DESKTOP.into(),
            systemd_run: SYSTEMD_RUN.into(),
            gtk_launch: GTK_LAUNCH.into(),
            apt_cache: APT_CACHE.into(),
            winrun: paths::BIN_WINRUN.into(),
            app_dirs: vec![PathBuf::from("/usr/share/applications"), user_data_home().join("applications")],
            wine_prefixes: paths::wine_prefixes_dir(),
            wine_recipes: paths::wine_recipes_dir(),
            confirm_timeout: CONFIRM_TIMEOUT,
            token_ttl: TOKEN_TTL,
            max_history: MAX_HISTORY,
        }
    }

    /// Configuration isolée sous `root` (tests) : aucun binaire réel n'est trouvé.
    pub fn under(root: &Path) -> Self {
        let missing = root.join("absent");
        Self {
            settings_file: root.join("config/ai.toml"),
            profile_file: root.join("config/profile.toml"),
            home: root.join("home"),
            apply_desktop: missing.join("apply-desktop"),
            systemd_run: missing.join("systemd-run"),
            gtk_launch: missing.join("gtk-launch"),
            apt_cache: missing.join("apt-cache"),
            winrun: missing.join("osmose-winrun"),
            app_dirs: vec![root.join("share/applications"), root.join("home/.local/share/applications")],
            wine_prefixes: root.join("home/.local/share/osmose/wine"),
            wine_recipes: root.join("home/.local/share/osmose/wine-recipes"),
            confirm_timeout: CONFIRM_TIMEOUT,
            token_ttl: TOKEN_TTL,
            max_history: MAX_HISTORY,
        }
    }
}

// ---------------------------------------------------------------- écriture atomique

/// Écrit `data` dans `path` atomiquement, avec les droits `mode` (répertoire parent créé en `0700`).
pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !dir.exists() {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    let name =
        path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "chemin sans nom de fichier"))?;
    let mut last_err = None;
    for _ in 0..8 {
        let suffix: u64 = rand::random();
        let tmp = dir.join(format!(".{}.{suffix:016x}.tmp", name.to_string_lossy()));
        let file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp);
        let mut file = match file {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(e);
                continue;
            }
            Err(e) => return Err(e),
        };
        let res = (|| {
            file.write_all(data)?;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, path)?;
            if let Ok(d) = fs::File::open(dir) {
                let _ = d.sync_all();
            }
            Ok(())
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        return res;
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("fichier temporaire impossible à créer")))
}

/// Lit un petit fichier texte (1 Mio maximum).
pub fn read_small(path: &Path) -> io::Result<String> {
    let meta = fs::metadata(path)?;
    if meta.len() > 1024 * 1024 {
        return Err(io::Error::other("fichier trop volumineux"));
    }
    fs::read_to_string(path)
}

// ---------------------------------------------------------------- réglages IA

/// Charge `ai.toml` ; crée le fichier avec les valeurs par défaut s'il manque.
/// Un fichier invalide est conservé tel quel (valeurs par défaut en mémoire).
pub fn load_settings(path: &Path) -> AiSettings {
    match read_small(path) {
        Ok(s) => match toml::from_str::<AiSettings>(&s) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("réglages IA invalides ({}), valeurs par défaut utilisées : {e}", path.display());
                AiSettings::default()
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let d = AiSettings::default();
            if let Err(e) = save_settings(path, &d) {
                tracing::warn!("impossible de créer {} : {e}", path.display());
            }
            d
        }
        Err(e) => {
            tracing::warn!("réglages IA illisibles ({}) : {e}", path.display());
            AiSettings::default()
        }
    }
}

pub fn save_settings(path: &Path, s: &AiSettings) -> io::Result<()> {
    let text = toml::to_string_pretty(s).map_err(io::Error::other)?;
    let header = "# Réglages IA d'Osmose (aucun secret ici ; les identifiants sont dans credentials/).\n";
    write_atomic(path, format!("{header}{text}").as_bytes(), 0o600)
}

/// Lit `ai.toml` tel qu'il est sur disque (`None` s'il manque, est illisible ou invalide).
pub fn read_settings(path: &Path) -> Option<AiSettings> {
    read_small(path).ok().and_then(|s| toml::from_str(&s).ok())
}

/// Lecture-modification-écriture de `ai.toml` : `change` s'applique au contenu **actuel** du
/// fichier, si bien que les modifications manuelles faites entre-temps sont conservées. Un
/// fichier invalide n'est jamais écrasé (erreur `InvalidData`).
pub fn update_settings(path: &Path, change: impl FnOnce(&mut AiSettings)) -> io::Result<AiSettings> {
    let mut s = match read_small(path) {
        Ok(text) => toml::from_str::<AiSettings>(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => AiSettings::default(),
        Err(e) => return Err(e),
    };
    change(&mut s);
    save_settings(path, &s)?;
    Ok(s)
}

/// Empreinte d'un fichier (date de modification et taille) pour détecter qu'il a changé.
pub type FileStamp = (std::time::SystemTime, u64);

pub fn file_stamp(path: &Path) -> Option<FileStamp> {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

// ---------------------------------------------------------------- profil

/// Charge le profil (valeurs par défaut s'il manque ou s'il est invalide).
pub fn load_profile(path: &Path) -> Profile {
    match read_small(path) {
        Ok(s) => match Profile::from_toml(&s) {
            Ok(p) if validate_profile(&p).is_ok() => p,
            Ok(_) | Err(_) => {
                tracing::warn!("profil invalide ({}), valeurs par défaut utilisées", path.display());
                Profile::default()
            }
        },
        Err(_) => Profile::default(),
    }
}

pub fn save_profile(path: &Path, p: &Profile) -> io::Result<()> {
    write_atomic(path, p.to_toml().as_bytes(), 0o600)
}

/// Identifiant `.desktop` acceptable comme favori (même règle que `apply-desktop`).
pub fn valid_favorite(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && id.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
        && !id.contains("..")
}

/// Validation d'un profil reçu (`SetProfile`) ; message en français.
pub fn validate_profile(p: &Profile) -> Result<(), String> {
    let lang_ok = {
        let (main, region) = match p.language.split_once('-') {
            Some((a, b)) => (a, Some(b)),
            None => (p.language.as_str(), None),
        };
        (2..=3).contains(&main.len())
            && main.chars().all(|c| c.is_ascii_lowercase())
            && region.is_none_or(|r| (2..=4).contains(&r.len()) && r.chars().all(|c| c.is_ascii_alphanumeric()))
    };
    if !lang_ok {
        return Err(format!("Langue invalide : « {} » (ex. fr, en, pt-BR).", p.language));
    }
    if !(0.75..=2.0).contains(&p.font_scale) {
        return Err("Taille du texte entre 0.75 et 2.0.".into());
    }
    if p.favorites.len() > 12 {
        return Err("12 favoris au maximum.".into());
    }
    if let Some(f) = p.favorites.iter().find(|f| !valid_favorite(f)) {
        return Err(format!("Identifiant d'application invalide : « {f} »."));
    }
    if p.usage.len() > 8 {
        return Err("Trop d'usages indiqués.".into());
    }
    if p.notes.len() > MAX_NOTES {
        return Err(format!("{MAX_NOTES} faits mémorisés au maximum."));
    }
    if p.notes.iter().any(|n| n.chars().count() > 200 || n.chars().any(|c| c.is_control())) {
        return Err("Fait mémorisé invalide (200 caractères au maximum, sans caractère de contrôle).".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_is_private_and_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/file.toml");
        write_atomic(&path, b"one", 0o600).unwrap();
        write_atomic(&path, b"two", 0o600).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dmode = fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777;
        assert_eq!(dmode, 0o700);
        // Aucun temporaire laissé derrière.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn settings_created_with_defaults_and_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ai.toml");
        let s = load_settings(&path);
        assert_eq!(s, AiSettings::default());
        assert!(path.exists(), "fichier par défaut créé");
        let mut s2 = s.clone();
        s2.active = Some(osmose_proto::assistant::ProviderKind::AnthropicApiKey);
        save_settings(&path, &s2).unwrap();
        assert_eq!(load_settings(&path), s2);
        // Fichier invalide : conservé, valeurs par défaut en mémoire.
        fs::write(&path, "active = 42").unwrap();
        assert_eq!(load_settings(&path), AiSettings::default());
        assert_eq!(fs::read_to_string(&path).unwrap(), "active = 42");
    }

    #[test]
    fn update_keeps_manual_edits_and_never_clobbers_an_invalid_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ai.toml");
        // Fichier absent : valeurs par défaut + modification.
        let s = update_settings(&path, |s| s.active = Some(osmose_proto::assistant::ProviderKind::Chatgpt)).unwrap();
        assert_eq!(s.active, Some(osmose_proto::assistant::ProviderKind::Chatgpt));
        assert_eq!(read_settings(&path), Some(s));
        // Modification manuelle, puis mise à jour d'un autre champ : l'édition reste.
        fs::write(&path, "anthropic_model = \"claude-sonnet-5-5\"\neffort = \"high\"\n").unwrap();
        let s =
            update_settings(&path, |s| s.active = Some(osmose_proto::assistant::ProviderKind::OpenaiApiKey)).unwrap();
        assert_eq!(s.anthropic_model, "claude-sonnet-5-5");
        assert_eq!(s.effort, "high");
        assert_eq!(read_settings(&path), Some(s));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        // Fichier invalide : erreur, contenu intact.
        fs::write(&path, "active = 42").unwrap();
        let e = update_settings(&path, |s| s.active = None).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(&path).unwrap(), "active = 42");
        assert_eq!(read_settings(&path), None);
        assert!(file_stamp(&path).is_some() && file_stamp(&dir.path().join("absent")).is_none());
    }

    #[test]
    fn profile_validation() {
        let mut p = Profile::default();
        assert!(validate_profile(&p).is_ok());
        p.language = "pt-BR".into();
        assert!(validate_profile(&p).is_ok());
        p.language = "../x".into();
        assert!(validate_profile(&p).is_err());
        p.language = "fr".into();
        p.font_scale = 3.0;
        assert!(validate_profile(&p).is_err());
        p.font_scale = 1.0;
        p.favorites = vec!["org.gnome.Calculator".into(), "a,b".into()];
        assert!(validate_profile(&p).is_err());
        p.favorites = vec!["../../etc/passwd".into()];
        assert!(validate_profile(&p).is_err());
        p.favorites = vec!["gimp".into()];
        p.notes = vec!["x".repeat(201)];
        assert!(validate_profile(&p).is_err());
    }

    #[test]
    fn invalid_profile_file_falls_back_to_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile.toml");
        fs::write(&path, "font_scale = 9.0").unwrap();
        assert_eq!(load_profile(&path), Profile::default());
        fs::write(&path, "theme = \"dark\"").unwrap();
        assert_eq!(load_profile(&path).theme, osmose_proto::profile::Theme::Dark);
    }
}
