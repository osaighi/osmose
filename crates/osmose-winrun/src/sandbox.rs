//! Bac à sable bubblewrap (`/usr/bin/bwrap`) de **chaque** processus Wine lancé par
//! osmose-winrun (programme, correctifs, création de préfixe, `reg`, `winecfg`, winetricks).
//!
//! - espaces de noms : `--unshare-all` (utilisateur, PID, IPC, UTS, cgroup) **sauf le réseau**
//!   (`--share-net` : un programme Windows peut en avoir besoin ; il voit donc aussi les sockets
//!   « abstraites » de l'hôte, dont celle du serveur X) ; `--disable-userns` ; `--die-with-parent` ;
//!   `--new-session` (pas de `TIOCSTI` vers le terminal) ; `--cap-drop ALL` ;
//! - environnement vidé (`--clearenv`) puis explicite (HOME, USER, LANG, PATH, DISPLAY, XAUTHORITY,
//!   WINE*, XDG_RUNTIME_DIR privé) ;
//! - système en lecture seule (`/usr`, `/etc`, liens `/bin`, `/lib*`…), `/proc` et `/dev` neufs,
//!   `/tmp` et `/run` vides (tmpfs) : **ni `/run/dbus` ni `/run/user/<uid>`**, donc ni bus système
//!   ni bus de session (un programme Windows ne peut pas appeler `org.osmose.Broker1` ou
//!   `Assistant1`) ; seul `/tmp/.X11-unix` est visible (lecture seule) pour l'affichage ;
//! - dossier personnel en **liste blanche** ([`plan_home`]) : le bac à sable voit un dossier
//!   personnel vide, en lecture seule, où seuls apparaissent les dossiers de données
//!   ([`WRITABLE`] : Documents, Téléchargements, Bureau, Images, Musique, Vidéos et leurs noms
//!   anglais, modifiables s'ils sont de vrais répertoires), quelques réglages utiles à Wine en
//!   lecture seule ([`VISIBLE`] : dossiers XDG, polices), un `~/.cache` vide et jetable, et le
//!   préfixe Wine de l'application. **Tout le reste est invisible** : fichiers de démarrage,
//!   programmes (`~/.local/bin`, Claude Code), réglages, historiques, identifiants de tous les
//!   programmes (connus ou non), fichiers WireGuard d'Osmose…
//! - dans les dossiers de données : la cible d'un lien symbolique situé ailleurs dans le dossier
//!   personnel (`~/.gitconfig -> Documents/dotfiles/gitconfig`, `~/.config -> Documents/…`) est
//!   en lecture seule (elle peut être chargée ou exécutée hors du bac à sable), ou masquée si le
//!   lien est un secret (`~/.aws/credentials -> …`) ; les métadonnées de dépôts que des outils
//!   exécutent d'eux-mêmes ([`VCS_METADATA`] : `.git`, `.hg`, `.envrc`, `.vscode`) sont en
//!   lecture seule ; les répertoires qui mènent à un chemin protégé sont « épinglés » (montés sur
//!   eux-mêmes : impossible de les renommer pour substituer un autre fichier) ; une cible absente
//!   ne peut pas être créée (son premier parent existant est reconstruit en lecture seule).
//! - les parcours sont bornés et **échouent fermés** : liens non vérifiés → dossiers de données
//!   en lecture seule ; liens des secrets non vérifiés → dossiers de données invisibles ;
//!   métadonnées non vérifiées → ce dossier en lecture seule (avertissement en français).
//! - après l'exécution ([`RunGuard`]) : le mode des dossiers de données est rétabli, les fichiers
//!   modifiés pendant l'exécution perdent leurs droits d'exécution, et un lanceur Linux
//!   (`.desktop`) déposé par le programme est rendu illisible (un gestionnaire de fichiers
//!   l'exécuterait hors du bac à sable).
//!
//! Les appels D-Bus d'osmose-winrun (demande d'installation, notifications, diagnostic) restent
//! hors du bac à sable. Seul root peut le désactiver : `[wine] sandbox = false` dans
//! `/etc/osmose/osmose.toml` (fichier appartenant à root, non modifiable par les autres).
//!
//! Aucun shell : `bwrap` reçoit un vecteur d'arguments ; les chemins (espaces compris) sont des
//! arguments séparés.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::wine::CmdSpec;

/// bubblewrap (paquet Debian `bubblewrap`).
pub const BWRAP: &str = "/usr/bin/bwrap";
/// Sous-commande interne exécutée **dans** le bac à sable : lance le programme puis attend la
/// fin du wineserver (`wineserver -w`), qui écrit le registre en partant. Sans elle, la fin du
/// premier processus terminerait l'espace de noms PID et tuerait le wineserver avant l'écriture.
pub const SUPERVISOR_ARG: &str = "__sandbox";
/// `PATH` dans le bac à sable.
pub const SANDBOX_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
/// Variable des substitutions de DLL de Wine.
pub const DLL_OVERRIDES: &str = "WINEDLLOVERRIDES";
/// Substitution toujours ajoutée dans le bac à sable.
pub const MENUBUILDER_OFF: &str = "winemenubuilder.exe=d";
/// Nombre maximal d'entrées remontées par répertoire reconstruit.
pub const MAX_ENTRIES_PER_DIR: usize = 4096;
/// Entrées examinées au plus pour trouver les liens symboliques du dossier personnel (hors
/// dossiers de données, `~/.cache` et préfixes Wine).
pub const MAX_LINK_SCAN: usize = 200_000;
/// Entrées examinées au plus dans les répertoires masqués (secrets) pour trouver leurs liens.
pub const MAX_MASK_SCAN: usize = 100_000;
/// Profondeur maximale (sous le dossier personnel) des liens symboliques examinés.
pub const LINK_SCAN_DEPTH: usize = 5;
/// Entrées examinées au plus par dossier de données (métadonnées de dépôts).
pub const MAX_DATA_SCAN: usize = 250_000;
/// Profondeur maximale (sous un dossier de données) des répertoires dont les métadonnées de
/// dépôts sont protégées (`Documents/a/b/c/.git`).
pub const DATA_SCAN_DEPTH: usize = 3;
/// Nombre maximal de règles de protection dans les dossiers visibles.
pub const MAX_RULES: usize = 65_536;
/// Entrées examinées au plus par le contrôle des dossiers de données après l'exécution.
pub const MAX_SWEEP: usize = 250_000;
/// Délai d'attente du wineserver après la fin d'une commande d'administration du préfixe
/// (`reg`, `winecfg`, `winetricks`…), avant d'arrêter ses processus (`wineserver -k`). Ne
/// s'applique pas à `wineboot --init` (création du modèle, voir `Isolation::wrap_init`).
pub const WINESERVER_GRACE: Duration = Duration::from_secs(60);

/// Message d'erreur (français) quand le bac à sable est indisponible.
pub fn unavailable_fr(detail: &str) -> String {
    let detail = detail.trim().trim_end_matches('.');
    format!(
        "Le bac à sable des programmes Windows (bubblewrap) est indisponible : {detail}. Par sécurité, \
         le programme n'a pas été lancé. Installez le paquet « bubblewrap » (il est installé avec Wine) \
         et vérifiez que le noyau autorise les espaces de noms utilisateur ; l'administrateur (root) \
         peut aussi désactiver ce bac à sable avec « [wine] sandbox = false » dans {} (déconseillé).",
        osmose_proto::paths::SYSTEM_CONFIG
    )
}

// ------------------------------------------------------------------------- réglage système

#[derive(Debug, Default, serde::Deserialize)]
struct SystemToml {
    #[serde(default)]
    wine: WineSection,
}

#[derive(Debug, Default, serde::Deserialize)]
struct WineSection {
    sandbox: Option<bool>,
}

/// Le bac à sable est-il activé ? Oui, sauf `[wine] sandbox = false` dans un fichier qui
/// appartient à root et que personne d'autre ne peut modifier. Fichier absent, illisible,
/// invalide ou mal protégé : activé.
pub fn sandbox_enabled(config: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(config) else {
        return true;
    };
    if meta.uid() != 0 || meta.permissions().mode() & 0o022 != 0 || !meta.is_file() || meta.len() > 1024 * 1024 {
        return true;
    }
    let Ok(text) = std::fs::read_to_string(config) else {
        return true;
    };
    toml::from_str::<SystemToml>(&text).ok().and_then(|t| t.wine.sandbox).unwrap_or(true)
}

// ------------------------------------------------------------------------- vue du dossier personnel

/// Seuls dossiers visibles **et modifiables** du dossier personnel (relatifs à celui-ci) :
/// dossiers de données de l'utilisateur, en français et en anglais. Montés seulement s'ils sont
/// de vrais répertoires (un lien est recréé tel quel, sans rendre sa cible visible).
pub const WRITABLE: &[&str] = &[
    "Documents",
    "Téléchargements",
    "Bureau",
    "Images",
    "Musique",
    "Vidéos",
    "Downloads",
    "Desktop",
    "Pictures",
    "Music",
    "Videos",
];

/// Seuls autres chemins visibles (lecture seule) : dossiers XDG (Wine y lit l'emplacement des
/// dossiers Bureau, Documents… de Windows) et polices de l'utilisateur. Un lien symbolique à
/// ces emplacements est recréé tel quel ; sa cible n'est pas rendue visible.
pub const VISIBLE: &[&str] =
    &[".config/user-dirs.dirs", ".config/user-dirs.locale", ".config/fontconfig", ".local/share/fonts", ".fonts"];

/// Remplacé par un tmpfs vide et jetable (caches de Wine, fontconfig, mesa…) : le cache de
/// l'hôte n'est ni lu ni modifié.
pub const SCRATCH: &str = ".cache";

/// Métadonnées de dépôts (ou de projets) que des outils exécutent d'eux-mêmes quand
/// l'utilisateur travaille dans le dossier (`core.fsmonitor`, crochets, `direnv`, tâches
/// d'éditeur) : en lecture seule dans les dossiers de données.
pub const VCS_METADATA: &[&str] = &[".git", ".hg", ".envrc", ".vscode"];

/// Secrets connus (relatifs au dossier personnel). Le dossier personnel n'étant visible qu'en
/// liste blanche, cette liste sert surtout à masquer la **cible** d'un lien symbolique qui
/// mènerait d'un de ces emplacements vers un dossier visible (`~/.ssh -> Documents/ssh`), et les
/// cibles des liens trouvés dans ces répertoires. Les répertoires d'Osmose, `~/.config/claude*`,
/// `$CLAUDE_CONFIG_DIR` et `$ANTHROPIC_CONFIG_DIR` s'y ajoutent ([`HomeInputs::standard`]).
pub const MASKED: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".claude",
    ".claude.json",
    ".config/anthropic",
    ".codex",
    ".local/share/keyrings",
    ".local/share/kwalletd",
    ".password-store",
    ".netrc",
    ".git-credentials",
    ".config/git/credentials",
    ".config/gh",
    ".config/hub",
    ".config/glab-cli",
    ".config/rclone",
    ".config/gcloud",
    ".config/sops",
    ".config/op",
    ".config/Bitwarden CLI",
    ".azure",
    ".docker",
    ".aws",
    ".kube",
    ".pki",
    ".npmrc",
    ".pypirc",
    ".pgpass",
    ".my.cnf",
    ".s3cfg",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".vault-token",
    ".bash_history",
    ".zsh_history",
    ".python_history",
    ".local/share/fish",
    ".mozilla",
    ".thunderbird",
    ".config/chromium",
    ".config/google-chrome",
    ".config/BraveSoftware",
    ".config/vivaldi",
    ".config/microsoft-edge",
    ".config/remmina",
    ".local/share/remmina",
    ".config/filezilla",
    ".purple",
];

/// Dossiers de l'utilisateur (clé XDG, nom français, nom anglais) : créés (s'ils manquent sous
/// leurs deux noms) et déclarés dans `~/.config/user-dirs.dirs` avant le premier modèle Wine,
/// pour que les dossiers Bureau, Téléchargements… de Windows soient ceux de l'utilisateur.
pub const USER_DIRS: &[(&str, &str, &str)] = &[
    ("DESKTOP", "Bureau", "Desktop"),
    ("DOWNLOAD", "Téléchargements", "Downloads"),
    ("DOCUMENTS", "Documents", "Documents"),
    ("MUSIC", "Musique", "Music"),
    ("PICTURES", "Images", "Pictures"),
    ("VIDEOS", "Vidéos", "Videos"),
];

/// Fichier des dossiers XDG (relatif au dossier personnel).
pub const USER_DIRS_FILE: &str = ".config/user-dirs.dirs";

/// Protection d'un chemin situé dans un dossier visible. Ordre : du plus restrictif au moins
/// restrictif ; quand deux règles visent le même chemin, la plus restrictive l'emporte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Protect {
    /// Masqué : répertoire vide en lecture seule, ou fichier vide ; ne peut pas être créé.
    Mask,
    /// Contenu visible, en lecture seule ; ne peut être ni remplacé ni créé.
    ReadOnly,
}

/// Chemin protégé (absolu, réel).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rule {
    pub path: PathBuf,
    pub kind: Protect,
}

/// Accès à un dossier visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    ReadWrite,
    ReadOnly,
}

/// Dossier (ou fichier) du dossier personnel visible dans le bac à sable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Area {
    pub path: PathBuf,
    pub access: Access,
}

/// Bornes des parcours (les constantes du module ; plus petites dans les tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub link_scan: usize,
    pub mask_scan: usize,
    pub data_scan: usize,
    pub entries_per_dir: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            link_scan: MAX_LINK_SCAN,
            mask_scan: MAX_MASK_SCAN,
            data_scan: MAX_DATA_SCAN,
            entries_per_dir: MAX_ENTRIES_PER_DIR,
        }
    }
}

/// Entrées du calcul de la vue du dossier personnel.
#[derive(Debug, Clone, Default)]
pub struct HomeInputs {
    /// Dossier personnel (canonique).
    pub home: PathBuf,
    /// Secrets supplémentaires (absolus) : répertoires d'Osmose, variables d'environnement.
    pub masked: Vec<PathBuf>,
    /// Jamais parcourus (préfixes Wine : leurs liens mènent aux dossiers de données).
    pub skip: Vec<PathBuf>,
    /// Répertoires de `PATH` (programmes lancés hors du bac à sable).
    pub path_dirs: Vec<PathBuf>,
    pub limits: Limits,
}

impl HomeInputs {
    /// Entrées d'après les emplacements d'Osmose et l'environnement (`PATH`,
    /// `$CLAUDE_CONFIG_DIR`, `$ANTHROPIC_CONFIG_DIR`).
    pub fn standard(
        home: &Path,
        osmose_dirs: &[PathBuf],
        data_dir: &Path,
        env_dirs: &[Option<&OsStr>],
        path_env: Option<&OsStr>,
    ) -> Self {
        let mut masked: Vec<PathBuf> = osmose_dirs.to_vec();
        masked.extend(env_dirs.iter().flatten().map(PathBuf::from).filter(|p| p.is_absolute()));
        let path_dirs =
            path_env.map(|p| std::env::split_paths(p).filter(|d| d.is_absolute()).collect()).unwrap_or_default();
        Self {
            home: home.to_path_buf(),
            masked,
            skip: vec![data_dir.to_path_buf()],
            path_dirs,
            limits: Limits::default(),
        }
    }
}

/// Opération de montage dans un dossier visible.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Op {
    /// Répertoire monté sur lui-même (modifiable) : il ne peut plus être renommé ni supprimé,
    /// donc un chemin protégé qu'il contient ne peut pas être substitué.
    Pin(PathBuf),
    /// Répertoire reconstruit : tmpfs en lecture seule où chaque entrée est remontée (rien de
    /// nouveau ne peut y apparaître).
    Rebuild(PathBuf),
    Mask(PathBuf),
    ReadOnly(PathBuf),
}

impl Op {
    fn path(&self) -> &Path {
        match self {
            Self::Pin(p) | Self::Rebuild(p) | Self::Mask(p) | Self::ReadOnly(p) => p,
        }
    }
    /// Ordre d'application : les plus hauts d'abord ; à profondeur égale, épinglage puis
    /// reconstruction puis protection.
    fn key(&self) -> (usize, u8, PathBuf) {
        let rank = match self {
            Self::Pin(_) => 0,
            Self::Rebuild(_) => 1,
            Self::Mask(_) => 2,
            Self::ReadOnly(_) => 3,
        };
        (self.path().components().count(), rank, self.path().to_path_buf())
    }
}

/// Vue du dossier personnel dans le bac à sable.
#[derive(Debug, Clone, Default)]
pub struct HomePlan {
    pub home: PathBuf,
    /// Dossiers visibles (montés).
    pub areas: Vec<Area>,
    /// Liens symboliques recréés (emplacement, cible) : dossiers de données ou réglages
    /// visibles qui sont des liens ; leur cible n'est pas rendue visible.
    pub links: Vec<(PathBuf, PathBuf)>,
    /// Protections à l'intérieur des dossiers visibles.
    pub rules: Vec<Rule>,
    /// Tous les secrets (lexicaux et réels, y compris hors des dossiers visibles).
    pub masks: Vec<PathBuf>,
    ops: Vec<Op>,
    /// Avertissements (français) : dossiers dégradés par sécurité.
    pub notices: Vec<String>,
}

impl HomePlan {
    /// `path` (réel) est-il visible dans le bac à sable (hors préfixe et montages ajoutés) ?
    pub fn visible(&self, path: &Path) -> bool {
        self.areas.iter().any(|a| path.starts_with(&a.path))
            && !self.rules.iter().any(|r| r.kind == Protect::Mask && path.starts_with(&r.path))
    }

    /// `path` est-il un secret (ou contenu dans un secret) ?
    pub fn masked(&self, path: &Path) -> bool {
        self.masks.iter().any(|m| path.starts_with(m))
    }

    /// Dossiers de données modifiables.
    pub fn writable(&self) -> impl Iterator<Item = &Path> {
        self.areas.iter().filter(|a| a.access == Access::ReadWrite).map(|a| a.path.as_path())
    }
}

fn lstat(p: &Path) -> Option<std::fs::Metadata> {
    std::fs::symlink_metadata(p).ok()
}

/// Les composants de `p` entre `home` (exclu) et `p` (exclu) sont-ils de vrais répertoires ?
fn real_parents(home: &Path, p: &Path) -> bool {
    let mut cur = p.parent();
    while let Some(c) = cur {
        if c == home {
            return true;
        }
        if !lstat(c).is_some_and(|m| m.is_dir()) {
            return false;
        }
        cur = c.parent();
    }
    false
}

/// Parcours borné (budget d'entrées partagé).
struct Walk {
    budget: usize,
    complete: bool,
    /// Entrées examinées par entrée de premier niveau (pour nommer le dossier le plus lourd).
    weight: BTreeMap<PathBuf, usize>,
}

impl Walk {
    fn new(budget: usize) -> Self {
        Self { budget, complete: true, weight: BTreeMap::new() }
    }

    fn heaviest(&self) -> Option<&Path> {
        self.weight.iter().max_by_key(|(_, n)| **n).map(|(p, _)| p.as_path())
    }
}

/// Liens symboliques sous `dir` (profondeur `depth`, sans suivre de lien ni changer de système
/// de fichiers) : `(lien, cible réelle)`.
fn scan_links(
    root: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    skip: &[PathBuf],
    walk: &mut Walk,
    out: &mut Vec<(PathBuf, PathBuf)>,
) {
    let Some(dev) = lstat(dir).filter(|m| m.is_dir()).map(|m| m.dev()) else {
        return;
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        if walk.budget == 0 {
            walk.complete = false;
            return;
        }
        walk.budget -= 1;
        let path = e.path();
        if let Ok(rel) = path.strip_prefix(root)
            && let Some(Component::Normal(first)) = rel.components().next()
        {
            *walk.weight.entry(root.join(first)).or_default() += 1;
        }
        if skip.contains(&path) {
            continue;
        }
        let Ok(ft) = e.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            if let Some(t) = resolve_existing(&path) {
                out.push((path, t));
            }
        } else if ft.is_dir() && depth + 1 < max_depth && lstat(&path).is_some_and(|m| m.dev() == dev) {
            scan_links(root, &path, depth + 1, max_depth, skip, walk, out);
        }
    }
}

/// Métadonnées de dépôts ([`VCS_METADATA`]) dans un dossier de données : `(chemin, est un lien)`.
/// `false` si le budget est épuisé (parcours incomplet).
fn scan_vcs(area: &Path, budget: &mut usize, out: &mut Vec<(PathBuf, bool)>) -> bool {
    let Some(dev) = lstat(area).map(|m| m.dev()) else {
        return true;
    };
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> = [(area.to_path_buf(), 0)].into();
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            if *budget == 0 {
                return false;
            }
            *budget -= 1;
            let Ok(ft) = e.file_type() else {
                continue;
            };
            let name = e.file_name();
            if VCS_METADATA.iter().any(|v| name == OsStr::new(v)) {
                out.push((e.path(), ft.is_symlink()));
            } else if ft.is_dir() && depth < DATA_SCAN_DEPTH && lstat(&e.path()).is_some_and(|m| m.dev() == dev) {
                queue.push_back((e.path(), depth + 1));
            }
        }
    }
    true
}

fn add_rule(rules: &mut BTreeMap<PathBuf, Protect>, path: PathBuf, kind: Protect) {
    let e = rules.entry(path).or_insert(kind);
    if kind < *e {
        *e = kind;
    }
}

/// Nom affichable (relatif au dossier personnel) d'un chemin.
fn shown(home: &Path, p: &Path) -> String {
    p.strip_prefix(home).map(|r| format!("~/{}", r.display())).unwrap_or_else(|_| p.display().to_string())
}

/// Calcule la vue du dossier personnel (voir la documentation du module). Erreur (lancement
/// refusé) seulement si le nombre de règles dépasse [`MAX_RULES`].
pub fn plan_home(inp: &HomeInputs) -> Result<HomePlan, String> {
    let home = inp.home.as_path();
    let mut notices = Vec::new();

    // 1. Secrets : chemins lexicaux et réels (une protection ne se contourne pas par un lien).
    let mut sources: Vec<PathBuf> = MASKED.iter().map(|r| home.join(r)).collect();
    if let Ok(rd) = std::fs::read_dir(home.join(".config")) {
        sources.extend(rd.flatten().filter(|e| e.file_name().as_bytes().starts_with(b"claude")).map(|e| e.path()));
    }
    sources.extend(inp.masked.iter().cloned());
    let mut masks: BTreeSet<PathBuf> = BTreeSet::new();
    for p in sources {
        let Some(l) = lexical(&p) else {
            continue;
        };
        if let Some(r) = resolve_existing(&l) {
            masks.insert(r);
        }
        masks.insert(l);
    }
    // Jamais le dossier personnel ni un de ses ancêtres.
    masks.retain(|m| !home.starts_with(m));

    // 2. Dossiers visibles.
    let mut areas: Vec<Area> = Vec::new();
    let mut links: Vec<(PathBuf, PathBuf)> = Vec::new();
    for name in WRITABLE {
        let p = home.join(name);
        match lstat(&p) {
            Some(m) if m.is_dir() => areas.push(Area { path: p, access: Access::ReadWrite }),
            Some(m) if m.file_type().is_symlink() => {
                if let Ok(t) = std::fs::read_link(&p) {
                    links.push((p, t));
                }
            }
            _ => {}
        }
    }
    for rel in VISIBLE {
        let p = home.join(rel);
        if !real_parents(home, &p) {
            continue;
        }
        match lstat(&p) {
            Some(m) if m.is_dir() || m.is_file() => areas.push(Area { path: p, access: Access::ReadOnly }),
            Some(m) if m.file_type().is_symlink() => {
                if let Ok(t) = std::fs::read_link(&p) {
                    links.push((p, t));
                }
            }
            _ => {}
        }
    }

    // 3. Règles : secrets, répertoires de PATH, cibles des liens symboliques.
    let mut rules: BTreeMap<PathBuf, Protect> = BTreeMap::new();
    for m in &masks {
        add_rule(&mut rules, m.clone(), Protect::Mask);
    }
    for d in inp.path_dirs.iter().filter_map(|d| lexical(d)).filter(|d| d.starts_with(home) && d != home) {
        if let Some(r) = resolve_existing(&d) {
            add_rule(&mut rules, r, Protect::ReadOnly);
        }
        add_rule(&mut rules, d, Protect::ReadOnly);
    }
    let mut skip: Vec<PathBuf> = WRITABLE.iter().map(|n| home.join(n)).collect();
    skip.push(home.join(SCRATCH));
    for s in inp.skip.iter().filter_map(|s| lexical(s)) {
        if let Some(r) = resolve_existing(&s) {
            skip.push(r);
        }
        skip.push(s);
    }
    // 3a. Liens dans les secrets : leur cible est masquée. Parcours incomplet : dossiers de
    // données invisibles (un secret pourrait s'y trouver).
    let mut mask_walk = Walk::new(inp.limits.mask_scan);
    let mut found = Vec::new();
    for m in masks.iter().filter(|m| m.starts_with(home) && !skip.iter().any(|s| m.starts_with(s))) {
        let depth = m.strip_prefix(home).map(|r| r.components().count()).unwrap_or(0);
        if lstat(m).is_some_and(|x| x.is_dir()) {
            scan_links(home, m, depth, (depth + 3).max(LINK_SCAN_DEPTH), &skip, &mut mask_walk, &mut found);
        }
    }
    for (_, t) in found.drain(..) {
        if t.starts_with(home) && !home.starts_with(&t) {
            add_rule(&mut rules, t, Protect::Mask);
        }
    }
    // 3b. Liens ailleurs dans le dossier personnel (fichiers de démarrage, réglages, programmes,
    // PATH) : leur cible est en lecture seule (masquée si le lien est dans un secret).
    let mut link_walk = Walk::new(inp.limits.link_scan);
    let mut skip_all = skip.clone();
    skip_all.extend(masks.iter().filter(|m| lstat(m).is_some_and(|x| x.is_dir())).cloned());
    scan_links(home, home, 0, LINK_SCAN_DEPTH, &skip_all, &mut link_walk, &mut found);
    for d in &inp.path_dirs {
        if d.starts_with(home) && !skip.iter().any(|s| d.starts_with(s)) {
            scan_links(home, d, 0, 1, &[], &mut link_walk, &mut found);
        }
    }
    for (l, t) in found {
        if !t.starts_with(home) || home.starts_with(&t) {
            continue;
        }
        let kind = if masks.iter().any(|m| l.starts_with(m)) { Protect::Mask } else { Protect::ReadOnly };
        add_rule(&mut rules, t, kind);
    }
    if !mask_walk.complete {
        let heavy = mask_walk.heaviest().map(|p| shown(home, p)).unwrap_or_default();
        notices.push(format!(
            "Trop de fichiers à vérifier dans vos dossiers protégés ({heavy}) : par sécurité, vos dossiers de \
             données (Documents, Téléchargements…) sont invisibles pour ce programme. Faites du tri dans ce \
             dossier pour les retrouver."
        ));
        areas.retain(|a| a.access == Access::ReadOnly);
    }
    if !link_walk.complete {
        let heavy = link_walk.heaviest().map(|p| shown(home, p)).unwrap_or_default();
        notices.push(format!(
            "Votre dossier personnel contient trop de fichiers pour vérifier ses liens symboliques (surtout \
             {heavy}) : par sécurité, vos dossiers de données sont en lecture seule pour ce programme. \
             Supprimez ce dossier s'il ne sert plus, ou déplacez-le dans Documents, pour retrouver l'écriture."
        ));
        for a in &mut areas {
            a.access = Access::ReadOnly;
        }
    }

    // 3c. Métadonnées de dépôts dans les dossiers de données modifiables.
    let mut vcs_links: Vec<PathBuf> = Vec::new();
    for a in areas.iter_mut().filter(|a| a.access == Access::ReadWrite) {
        let mut budget = inp.limits.data_scan;
        let mut found = Vec::new();
        if !scan_vcs(&a.path, &mut budget, &mut found) {
            notices.push(format!(
                "Le dossier {} contient trop de fichiers pour y vérifier les dépôts (git…) : il est en lecture \
                 seule pour ce programme.",
                shown(home, &a.path)
            ));
            a.access = Access::ReadOnly;
            continue;
        }
        for (p, is_link) in found {
            if is_link {
                vcs_links.push(p);
            } else {
                add_rule(&mut rules, p, Protect::ReadOnly);
            }
        }
    }

    // 4. Un secret qui contient (ou est) un dossier visible le cache ; une protection en
    // lecture seule qui le contient le met en lecture seule.
    areas.retain(|a| !rules.iter().any(|(p, k)| *k == Protect::Mask && a.path.starts_with(p)));
    for a in &mut areas {
        if a.access == Access::ReadWrite && rules.iter().any(|(p, k)| *k == Protect::ReadOnly && a.path.starts_with(p))
        {
            a.access = Access::ReadOnly;
        }
    }
    vcs_links.retain(|l| areas.iter().any(|a| a.access == Access::ReadWrite && l.starts_with(&a.path)));

    // 5. Règles utiles : strictement à l'intérieur d'un dossier visible (lecture seule : seuls
    // les masques comptent).
    let mut kept: BTreeMap<PathBuf, Protect> = BTreeMap::new();
    for (p, k) in rules {
        if let Some(a) = areas.iter().find(|a| p.starts_with(&a.path) && p != a.path)
            && (k == Protect::Mask || a.access == Access::ReadWrite)
        {
            kept.insert(p, k);
        }
    }
    if kept.len() > MAX_RULES {
        return Err(format!(
            "Trop de chemins à protéger dans vos dossiers de données ({} ; maximum {MAX_RULES}) : par sécurité, \
             le programme n'a pas été lancé. Supprimez des liens symboliques qui mènent vers Documents, \
             Téléchargements…",
            kept.len()
        ));
    }

    // 6. Opérations, dossier par dossier ; un dossier qu'on ne peut pas protéger finement
    // (répertoire à reconstruire trop grand) passe entièrement en lecture seule.
    let mut ops: BTreeSet<Op> = BTreeSet::new();
    for a in areas.iter_mut() {
        let inside: Vec<(&PathBuf, &Protect)> =
            kept.iter().filter(|(p, _)| p.starts_with(&a.path) && **p != a.path).collect();
        let covered = |p: &Path, by_mask_only: bool| {
            inside.iter().any(|(q, k)| p != q.as_path() && p.starts_with(q) && (!by_mask_only || **k == Protect::Mask))
        };
        let protected = |p: &Path| inside.iter().any(|(q, _)| p.starts_with(q));
        let mut mine: BTreeSet<Op> = BTreeSet::new();
        let mut ok = true;
        let pins = |mine: &mut BTreeSet<Op>, target: &Path| {
            let mut cur = target.parent();
            while let Some(x) = cur {
                if x == a.path || !x.starts_with(&a.path) {
                    break;
                }
                if !protected(x) {
                    mine.insert(Op::Pin(x.to_path_buf()));
                }
                cur = x.parent();
            }
        };
        let max_entries = inp.limits.entries_per_dir;
        let fits = |dir: &Path| std::fs::read_dir(dir).map(|rd| rd.count() <= max_entries).unwrap_or(false);
        for (p, k) in &inside {
            if a.access == Access::ReadOnly {
                if **k == Protect::Mask && !covered(p, true) && lstat(p).is_some() {
                    mine.insert(Op::Mask((*p).clone()));
                }
                continue;
            }
            if covered(p, **k == Protect::Mask) {
                continue;
            }
            match lstat(p) {
                Some(m) if !m.file_type().is_symlink() => {
                    pins(&mut mine, p);
                    mine.insert(if **k == Protect::Mask { Op::Mask((*p).clone()) } else { Op::ReadOnly((*p).clone()) });
                }
                found => {
                    // Lien (règle sur l'entrée elle-même) ou cible absente : le premier parent
                    // existant est reconstruit, rien ne peut y être créé ni remplacé.
                    let mut e = if found.is_some() { p.parent() } else { Some(p.as_path()) };
                    while let Some(x) = e
                        && lstat(x).is_none_or(|m| !m.is_dir())
                    {
                        e = x.parent();
                    }
                    let Some(e) = e.filter(|e| e.starts_with(&a.path)) else {
                        continue;
                    };
                    if protected(e) {
                        continue;
                    }
                    if !fits(e) {
                        ok = false;
                        break;
                    }
                    pins(&mut mine, e);
                    mine.insert(Op::Rebuild(e.to_path_buf()));
                }
            }
        }
        if ok && a.access == Access::ReadWrite {
            for l in vcs_links.iter().filter(|l| l.starts_with(&a.path)) {
                let Some(e) = l.parent() else { continue };
                if protected(e) {
                    continue;
                }
                if !fits(e) {
                    ok = false;
                    break;
                }
                pins(&mut mine, e);
                mine.insert(Op::Rebuild(e.to_path_buf()));
            }
        }
        if !ok {
            notices.push(format!(
                "Le dossier {} ne peut pas être protégé finement (un de ses répertoires a plus de {} \
                 entrées) : il est en lecture seule pour ce programme.",
                shown(home, &a.path),
                inp.limits.entries_per_dir
            ));
            a.access = Access::ReadOnly;
            mine.retain(|o| matches!(o, Op::Mask(_)));
            // Masques seulement (lecture seule) : ceux des cibles existantes.
            for (p, k) in &inside {
                if **k == Protect::Mask && !covered(p, true) && lstat(p).is_some_and(|m| !m.file_type().is_symlink()) {
                    mine.insert(Op::Mask((*p).clone()));
                }
            }
        }
        ops.extend(mine);
    }
    let mut ops: Vec<Op> = ops.into_iter().collect();
    ops.sort_by_key(Op::key);
    ops.dedup();

    areas.sort_by(|a, b| a.path.cmp(&b.path));
    let rules: Vec<Rule> = kept
        .into_iter()
        .filter(|(p, _)| areas.iter().any(|a| p.starts_with(&a.path)))
        .map(|(path, kind)| Rule { path, kind })
        .collect();
    Ok(HomePlan { home: home.to_path_buf(), areas, links, rules, masks: masks.into_iter().collect(), ops, notices })
}

/// Crée, s'ils manquent, les dossiers de l'utilisateur ([`USER_DIRS`]) et, s'il n'existe pas,
/// `~/.config/user-dirs.dirs` qui les déclare (Wine en tire les dossiers Bureau, Documents…
/// de Windows). Jamais à travers un lien symbolique ; un fichier existant n'est jamais modifié.
/// Sans `user-dirs.dirs`, tous les dossiers de [`USER_DIRS`] manquants sont créés (noms français)
/// puis déclarés ; avec un `user-dirs.dirs` existant, seuls Documents et Téléchargements le sont.
pub fn ensure_user_dirs(home: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    let file = home.join(USER_DIRS_FILE);
    let declared = lstat(&file).is_some();
    let config_ok = match lstat(&home.join(".config")) {
        Some(m) => m.is_dir(),
        None => std::fs::DirBuilder::new().mode(0o700).create(home.join(".config")).is_ok(),
    };
    let mut lines = Vec::new();
    for (key, fr, en) in USER_DIRS {
        if declared && !matches!(*key, "DOCUMENTS" | "DOWNLOAD") {
            continue;
        }
        let chosen = [fr, en].into_iter().find(|n| lstat(&home.join(n)).is_some_and(|m| m.is_dir()));
        let chosen = match chosen {
            Some(n) => Some(*n),
            // Rien sous les deux noms : créé (nom français). Un lien ou un fichier à ce nom : rien.
            None if [fr, en].iter().all(|n| lstat(&home.join(n)).is_none()) => {
                std::fs::DirBuilder::new().mode(0o755).create(home.join(fr)).ok().map(|_| *fr)
            }
            None => None,
        };
        if let Some(n) = chosen {
            lines.push(format!("XDG_{key}_DIR=\"$HOME/{n}\""));
        }
    }
    if !declared && config_ok && !lines.is_empty() {
        let text = format!("# Dossiers de l'utilisateur (XDG), créés par Osmose ; modifiable.\n{}\n", lines.join("\n"));
        let _ = crate::fsutil::write_atomic(&file, text.as_bytes(), 0o644);
    }
}

/// Chemin sans `.`/`..` (purement lexical).
fn lexical(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::RootDir => out.push("/"),
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => return None,
        }
    }
    out.is_absolute().then_some(out)
}

/// Résout les liens symboliques de la partie existante de `path` (la fin absente est ajoutée
/// telle quelle) : c'est là qu'un programme écrirait réellement.
pub fn resolve_existing(path: &Path) -> Option<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut tail: Vec<OsString> = Vec::new();
    for _ in 0..64 {
        if std::fs::symlink_metadata(&existing).is_ok() {
            // Lien symbolique pendant : on suit sa cible à la main.
            let base = match std::fs::canonicalize(&existing) {
                Ok(c) => c,
                Err(_) => {
                    let target = std::fs::read_link(&existing).ok()?;
                    let parent = existing.parent()?;
                    let joined = lexical(&parent.join(target))?;
                    if joined == existing {
                        return None;
                    }
                    let mut p = resolve_existing(&joined)?;
                    for t in tail.iter().rev() {
                        p.push(t);
                    }
                    return Some(p);
                }
            };
            let mut p = base;
            for t in tail.iter().rev() {
                p.push(t);
            }
            return Some(p);
        }
        tail.push(existing.file_name()?.to_os_string());
        existing = existing.parent()?.to_path_buf();
    }
    None
}

// ------------------------------------------------------------------------- vecteur bwrap

/// Montage du préfixe Wine de l'application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrefixMount {
    /// Préfixe complet : `path` (hôte) monté en lecture-écriture au même endroit.
    Full { path: PathBuf },
    /// Préfixe partagé : modèle `lower` (lecture seule) + `upper`/`work` propres à l'application,
    /// superposés (overlayfs) sur `dest`.
    Overlay { lower: PathBuf, upper: PathBuf, work: PathBuf, dest: PathBuf },
}

impl PrefixMount {
    /// `WINEPREFIX` dans le bac à sable.
    pub fn wineprefix(&self) -> &Path {
        match self {
            Self::Full { path } => path,
            Self::Overlay { dest, .. } => dest,
        }
    }
}

/// Paramètres du bac à sable pour un utilisateur.
#[derive(Debug, Clone)]
pub struct Sandbox {
    pub bwrap: PathBuf,
    /// Dossier personnel (canonique).
    pub home: PathBuf,
    pub uid: u32,
    /// Variables d'environnement de base (sans WINE*).
    pub env: Vec<(String, OsString)>,
    /// Entrées de la vue du dossier personnel.
    pub inputs: HomeInputs,
    /// `osmose-winrun` (superviseur exécuté dans le bac à sable).
    pub supervisor: PathBuf,
    /// `wineserver` (attente de fin), s'il est connu.
    pub wineserver: Option<PathBuf>,
    /// Fichier `XAUTHORITY`, s'il existe.
    pub xauthority: Option<PathBuf>,
    /// Racine du système (`/` ; remplaçable dans les tests pour les liens `/bin`, `/lib*`…).
    pub system_root: PathBuf,
    /// Vue du dossier personnel, calculée au premier usage (après la création des dossiers de
    /// l'utilisateur par [`crate::prefix::Isolation::check`]).
    pub plan: OnceLock<Result<HomePlan, String>>,
}

/// Accumulateur d'arguments bwrap.
#[derive(Default)]
struct Args {
    v: Vec<OsString>,
    /// tmpfs à remonter en lecture seule à la fin (après les montages qu'ils contiennent).
    remount_ro: Vec<PathBuf>,
}

impl Args {
    fn push(&mut self, items: &[&OsStr]) {
        self.v.extend(items.iter().map(|s| s.to_os_string()));
    }
    fn bind(&mut self, flag: &str, src: &Path, dest: &Path) {
        self.push(&[OsStr::new(flag), src.as_os_str(), dest.as_os_str()]);
    }
    fn tmpfs(&mut self, dest: &Path, mode: u32, read_only: bool) {
        let perms = format!("{:04o}", mode & 0o7777);
        self.push(&[OsStr::new("--perms"), OsStr::new(&perms), OsStr::new("--tmpfs"), dest.as_os_str()]);
        if read_only {
            self.remount_ro.push(dest.to_path_buf());
        }
    }
    fn symlink(&mut self, target: &Path, dest: &Path) {
        self.push(&[OsStr::new("--symlink"), target.as_os_str(), dest.as_os_str()]);
    }
}

/// Reconstruit `dir` (répertoire réel d'un dossier modifiable) : tmpfs en lecture seule où
/// chaque entrée existante est remontée (modifiable) ; les liens sont recréés tels quels ;
/// sockets, tubes nommés et périphériques ne sont jamais remontés.
fn rebuild_dir(a: &mut Args, dir: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(dir).map_err(|e| format!("{} illisible : {e}", dir.display()))?;
    let mut entries: Vec<(OsString, std::fs::FileType)> = Vec::new();
    for e in std::fs::read_dir(dir).map_err(|e| format!("{} illisible : {e}", dir.display()))? {
        let e = e.map_err(|e| format!("{} illisible : {e}", dir.display()))?;
        let ft = e.file_type().map_err(|e| format!("{} illisible : {e}", dir.display()))?;
        entries.push((e.file_name(), ft));
        if entries.len() > MAX_ENTRIES_PER_DIR {
            return Err(format!(
                "trop d'entrées dans {} (plus de {MAX_ENTRIES_PER_DIR}) ; rangez-les dans des sous-dossiers",
                dir.display()
            ));
        }
    }
    a.tmpfs(dir, meta.permissions().mode(), true);
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, ft) in entries {
        let path = dir.join(&name);
        if ft.is_dir() || ft.is_file() {
            a.bind("--bind", &path, &path);
        } else if ft.is_symlink() {
            let target = std::fs::read_link(&path).map_err(|e| format!("{} illisible : {e}", path.display()))?;
            a.symlink(&target, &path);
        }
    }
    Ok(())
}

/// Arguments du dossier personnel (montages + liste des tmpfs à passer en lecture seule).
fn home_args(a: &mut Args, home: &Path, plan: &HomePlan) -> Result<(), String> {
    let meta = std::fs::metadata(home).map_err(|e| format!("{} illisible : {e}", home.display()))?;
    a.tmpfs(home, meta.permissions().mode(), true);
    for area in &plan.areas {
        a.bind(if area.access == Access::ReadWrite { "--bind" } else { "--ro-bind" }, &area.path, &area.path);
    }
    for (dest, target) in &plan.links {
        a.symlink(target, dest);
    }
    a.tmpfs(&home.join(SCRATCH), 0o700, false);
    for op in &plan.ops {
        match op {
            Op::Pin(x) => a.bind("--bind", x, x),
            Op::Rebuild(e) => rebuild_dir(a, e)?,
            Op::Mask(p) => match lstat(p) {
                Some(m) if m.is_dir() => a.tmpfs(p, 0o700, true),
                Some(m) if !m.file_type().is_symlink() => a.bind("--ro-bind", Path::new("/dev/null"), p),
                _ => {}
            },
            Op::ReadOnly(p) => {
                if lstat(p).is_some_and(|m| !m.file_type().is_symlink()) {
                    a.bind("--ro-bind", p, p);
                }
            }
        }
    }
    Ok(())
}

/// Le chemin (canonique) est-il visible dans le bac à sable sans montage supplémentaire ?
pub fn visible(sb: &Sandbox, path: &Path) -> bool {
    if path.starts_with("/usr") || path.starts_with("/etc") {
        return true;
    }
    sb.plan().is_ok_and(|p| p.visible(path))
}

/// Emplacements (supports amovibles, partages, autres comptes) dont le **répertoire** d'un
/// programme peut être monté (installeur + fichiers voisins). Ailleurs (`/tmp`, `/run`,
/// `/var`…, où se trouvent des sockets d'IPC comme le bus de session dans `/run/user/<uid>`),
/// seul le fichier du programme est monté.
const DIR_BIND_ROOTS: &[&str] = &["/media", "/mnt", "/srv", "/opt", "/home", "/run/media"];

/// Montage (lecture seule) qui rend `exe` (canonique) visible : rien s'il l'est déjà ; dans le
/// dossier personnel, son répertoire (jamais le dossier personnel lui-même, ni un répertoire
/// qui contient un secret), sinon le fichier seul ; ailleurs, son répertoire sous
/// [`DIR_BIND_ROOTS`] (au moins deux niveaux sous la racine, jamais un ancêtre du dossier
/// personnel, jamais un répertoire qui contient un secret), sinon le fichier seul. Refusé
/// dans un secret.
pub fn exe_mount(sb: &Sandbox, exe: &Path) -> Result<Option<PathBuf>, String> {
    if visible(sb, exe) {
        return Ok(None);
    }
    let plan = sb.plan()?;
    if plan.masked(exe) || plan.rules.iter().any(|r| r.kind == Protect::Mask && exe.starts_with(&r.path)) {
        return Err(format!(
            "« {} » se trouve dans un dossier protégé (masqué dans le bac à sable) : copiez-le ailleurs \
             dans votre dossier personnel, par exemple dans Téléchargements.",
            exe.display()
        ));
    }
    let parent = exe.parent().unwrap_or(Path::new("/"));
    let holds_secret = plan.masks.iter().any(|m| m.starts_with(parent));
    let dir_ok = if parent.starts_with(&sb.home) {
        parent != sb.home && !holds_secret
    } else {
        DIR_BIND_ROOTS.iter().any(|r| parent.starts_with(r) && parent != Path::new(r))
            && !sb.home.starts_with(parent)
            && !(parent.starts_with("/home") && parent.components().count() < 3)
            && !holds_secret
    };
    Ok(Some(if dir_ok { parent.to_path_buf() } else { exe.to_path_buf() }))
}

/// État avant une exécution : mode des dossiers de données, heure de début.
#[derive(Debug, Clone)]
pub struct RunGuard {
    since: SystemTime,
    roots: Vec<(PathBuf, u32)>,
}

/// Ce que le contrôle après exécution a corrigé.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Aftermath {
    /// Dossiers de données dont le mode a été rétabli.
    pub restored: Vec<PathBuf>,
    /// Lanceurs Linux (`.desktop`) déposés pendant l'exécution, rendus illisibles.
    pub neutralized: Vec<PathBuf>,
    /// Fichiers modifiés pendant l'exécution qui ont perdu leurs droits d'exécution.
    pub stripped: Vec<PathBuf>,
    /// Contrôle incomplet (trop de fichiers).
    pub incomplete: bool,
}

impl Aftermath {
    /// Message français pour l'utilisateur, s'il y a lieu.
    pub fn summary_fr(&self, home: &Path) -> Option<String> {
        let list = |v: &[PathBuf]| v.iter().take(3).map(|p| shown(home, p)).collect::<Vec<_>>().join(", ");
        let mut parts = Vec::new();
        if !self.neutralized.is_empty() {
            parts.push(format!(
                "{} lanceur(s) Linux (.desktop) créé(s) par le programme Windows ont été rendus illisibles \
                 par sécurité ({})",
                self.neutralized.len(),
                list(&self.neutralized)
            ));
        }
        if !self.stripped.is_empty() {
            parts.push(format!(
                "{} fichier(s) modifié(s) pendant son exécution ont perdu leur droit d'exécution ({})",
                self.stripped.len(),
                list(&self.stripped)
            ));
        }
        if !self.restored.is_empty() {
            parts.push(format!("les droits de {} ont été rétablis", list(&self.restored)));
        }
        if self.incomplete {
            parts.push("le contrôle des fichiers créés n'a pas pu être complet (trop de fichiers)".into());
        }
        (!parts.is_empty()).then(|| format!("{}.", parts.join(" ; ")))
    }
}

/// Le fichier est-il un lanceur Linux (nom ou contenu, comme le détecte shared-mime-info) ?
pub fn is_desktop_entry(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if name.ends_with(".desktop") || name.ends_with(".kdelnk") {
        return true;
    }
    let mut head = Vec::with_capacity(512);
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(512).read_to_end(&mut head);
    }
    [&b"[Desktop Entry]"[..], b"[Desktop Action", b"[KDE Desktop Entry]"]
        .iter()
        .any(|pat| head.windows(pat.len()).any(|w| w == *pat))
}

fn ctime(m: &std::fs::Metadata) -> SystemTime {
    let secs = u64::try_from(m.ctime()).unwrap_or(0);
    let nanos = u32::try_from(m.ctime_nsec()).unwrap_or(0);
    UNIX_EPOCH + Duration::new(secs, nanos.min(999_999_999))
}

impl RunGuard {
    /// Contrôle après exécution (le bac à sable est terminé : plus aucun de ses processus).
    pub fn finish(self) -> Aftermath {
        let mut out = Aftermath::default();
        let mut budget = MAX_SWEEP;
        for (root, mode) in &self.roots {
            if let Some(m) = lstat(root).filter(|m| m.is_dir())
                && m.permissions().mode() & 0o7777 != *mode
                && std::fs::set_permissions(root, std::fs::Permissions::from_mode(*mode)).is_ok()
            {
                out.restored.push(root.clone());
            }
            let mut stack = vec![(root.clone(), 0usize)];
            while let Some((dir, depth)) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for e in rd.flatten() {
                    if budget == 0 {
                        out.incomplete = true;
                        return out;
                    }
                    budget -= 1;
                    let Ok(ft) = e.file_type() else {
                        continue;
                    };
                    let path = e.path();
                    if ft.is_dir() {
                        if depth < 32 {
                            stack.push((path, depth + 1));
                        }
                        continue;
                    }
                    if !ft.is_file() {
                        continue;
                    }
                    let Some(m) = lstat(&path).filter(|m| m.is_file()) else {
                        continue;
                    };
                    if ctime(&m) < self.since {
                        continue;
                    }
                    let mode = m.permissions().mode() & 0o7777;
                    if is_desktop_entry(&path) {
                        if mode != 0 && std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).is_ok()
                        {
                            out.neutralized.push(path);
                        }
                    } else if mode & 0o111 != 0
                        && std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode & !0o7111)).is_ok()
                    {
                        out.stripped.push(path);
                    }
                }
            }
        }
        out
    }
}

impl Sandbox {
    /// Paramètres d'après l'environnement du processus.
    pub fn from_env(supervisor: PathBuf, wineserver: Option<PathBuf>) -> Result<Self, String> {
        let home = std::env::var_os("HOME").ok_or("HOME n'est pas défini")?;
        let home = std::fs::canonicalize(&home).map_err(|e| format!("dossier personnel introuvable : {e}"))?;
        let uid = nix::unistd::getuid().as_raw();
        let mut env: Vec<(String, OsString)> = vec![
            ("HOME".into(), home.clone().into_os_string()),
            ("PATH".into(), SANDBOX_PATH.into()),
            ("XDG_RUNTIME_DIR".into(), format!("/run/user/{uid}").into()),
        ];
        for k in ["USER", "LOGNAME", "LANG", "LANGUAGE", "LC_ALL", "LC_MESSAGES", "TZ", "TERM", "DISPLAY"] {
            if let Some(v) = std::env::var_os(k).filter(|v| !v.is_empty() && !v.as_bytes().contains(&0)) {
                env.push((k.into(), v));
            }
        }
        // Le dossier personnel est invisible : le fichier d'autorisation X (par défaut
        // ~/.Xauthority) est monté explicitement.
        let xauthority = std::env::var_os("XAUTHORITY")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| Some(home.join(".Xauthority")))
            .and_then(|p| std::fs::canonicalize(p).ok())
            .filter(|p| p.is_file());
        if let Some(x) = &xauthority {
            env.push(("XAUTHORITY".into(), x.clone().into_os_string()));
        }
        let osmose_dirs: Vec<PathBuf> = [
            osmose_proto::paths::user_config_dir(),
            osmose_proto::paths::user_state_dir(),
            osmose_proto::paths::user_data_dir(),
        ]
        .into_iter()
        .map(|d| resolve_existing(&d).unwrap_or(d))
        .collect();
        let claude = std::env::var_os("CLAUDE_CONFIG_DIR");
        let anthropic = std::env::var_os("ANTHROPIC_CONFIG_DIR");
        let inputs = HomeInputs::standard(
            &home,
            &osmose_dirs,
            &osmose_dirs[2],
            &[claude.as_deref(), anthropic.as_deref()],
            std::env::var_os("PATH").as_deref(),
        );
        Ok(Self {
            bwrap: BWRAP.into(),
            home,
            uid,
            env,
            inputs,
            supervisor,
            wineserver,
            xauthority,
            system_root: "/".into(),
            plan: OnceLock::new(),
        })
    }

    /// Vue du dossier personnel (calculée une fois).
    pub fn plan(&self) -> Result<&HomePlan, String> {
        self.plan.get_or_init(|| plan_home(&self.inputs)).as_ref().map_err(Clone::clone)
    }

    /// État des dossiers de données avant une exécution (voir [`RunGuard::finish`]).
    pub fn guard(&self) -> RunGuard {
        let roots = self
            .plan()
            .map(|p| {
                p.writable()
                    .filter_map(|a| {
                        lstat(a).filter(|m| m.is_dir()).map(|m| (a.to_path_buf(), m.permissions().mode() & 0o7777))
                    })
                    .collect()
            })
            .unwrap_or_default();
        RunGuard { since: SystemTime::now() - Duration::from_secs(1), roots }
    }

    fn system_args(&self, a: &mut Args) {
        a.push(
            &[
                "--unshare-all",
                "--share-net",
                "--unshare-user",
                "--disable-userns",
                "--die-with-parent",
                "--new-session",
                "--cap-drop",
                "ALL",
                "--clearenv",
            ]
            .map(OsStr::new),
        );
        a.bind("--ro-bind", Path::new("/usr"), Path::new("/usr"));
        for name in ["bin", "sbin", "lib", "lib32", "lib64", "libx32"] {
            let host = self.system_root.join(name);
            let dest = Path::new("/").join(name);
            match std::fs::symlink_metadata(&host) {
                Ok(m) if m.file_type().is_symlink() => {
                    if let Ok(t) = std::fs::read_link(&host) {
                        a.symlink(&t, &dest);
                    }
                }
                Ok(m) if m.is_dir() => a.bind("--ro-bind", &dest, &dest),
                _ => {}
            }
        }
        a.bind("--ro-bind", Path::new("/etc"), Path::new("/etc"));
        // /etc/resolv.conf peut pointer vers /run (systemd-resolved) : seul ce fichier est monté.
        if let Ok(real) = std::fs::canonicalize(self.system_root.join("etc/resolv.conf"))
            && real.starts_with("/run")
            && real.is_file()
        {
            a.bind("--ro-bind", &real, &real);
        }
        a.push(&["--proc", "/proc", "--dev", "/dev"].map(OsStr::new));
        a.tmpfs(Path::new("/tmp"), 0o1777, false);
        if self.system_root.join("tmp/.X11-unix").is_dir() {
            a.bind("--ro-bind", Path::new("/tmp/.X11-unix"), Path::new("/tmp/.X11-unix"));
        }
        // /run vide : ni /run/dbus (bus système) ni /run/user/<uid> (bus de session, PulseAudio…).
        a.tmpfs(Path::new("/run"), 0o755, false);
        let runtime = PathBuf::from(format!("/run/user/{}", self.uid));
        a.push(&[OsStr::new("--perms"), OsStr::new("0700"), OsStr::new("--dir"), runtime.as_os_str()]);
        for p in ["/var/cache/fontconfig", "/sys/devices/system/cpu"] {
            if self.system_root.join(p.trim_start_matches('/')).is_dir() {
                a.bind("--ro-bind", Path::new(p), Path::new(p));
            }
        }
    }

    /// Commande bwrap qui exécute `spec` dans le bac à sable, avec le préfixe `mount` et les
    /// chemins supplémentaires `extra_ro` (lecture seule ; ex. dossier du programme). `spec.cwd`
    /// doit être visible dans le bac à sable. Les processus Windows lancés par le programme
    /// peuvent lui survivre (lanceurs) : l'attente du wineserver n'est pas bornée.
    pub fn command(
        &self,
        spec: &CmdSpec,
        mount: Option<&PrefixMount>,
        extra_ro: &[PathBuf],
    ) -> Result<CmdSpec, String> {
        self.command_with(spec, mount, extra_ro, None)
    }

    /// Comme [`Sandbox::command`], avec une attente du wineserver bornée à `grace` après la fin
    /// du programme (commandes d'administration du préfixe : `reg`, `winecfg`, `winetricks`…).
    pub fn command_with(
        &self,
        spec: &CmdSpec,
        mount: Option<&PrefixMount>,
        extra_ro: &[PathBuf],
        grace: Option<Duration>,
    ) -> Result<CmdSpec, String> {
        let plan = self.plan()?;
        let mut a = Args::default();
        self.system_args(&mut a);
        home_args(&mut a, &self.home, plan)?;
        match mount {
            Some(PrefixMount::Full { path }) => a.bind("--bind", path, path),
            Some(PrefixMount::Overlay { lower, upper, work, dest }) => {
                a.push(&[OsStr::new("--overlay-src"), lower.as_os_str()]);
                a.push(&[OsStr::new("--overlay"), upper.as_os_str(), work.as_os_str(), dest.as_os_str()]);
            }
            None => {}
        }
        for p in extra_ro {
            a.bind("--ro-bind", p, p);
        }
        if let Some(x) = &self.xauthority {
            a.bind("--ro-bind", x, x);
        }
        if !self.supervisor.starts_with("/usr") {
            a.bind("--ro-bind", &self.supervisor, &self.supervisor);
        }
        // Les tmpfs reconstruits passent en lecture seule une fois leurs montages faits
        // (les plus profonds d'abord ; `--remount-ro` n'est pas récursif).
        let mut ro = std::mem::take(&mut a.remount_ro);
        ro.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        for p in ro {
            a.push(&[OsStr::new("--remount-ro"), p.as_os_str()]);
        }
        // Environnement explicite : base, puis variables de la commande (WINEPREFIX, …).
        // winemenubuilder est toujours désactivé : ses entrées de menu et associations de
        // fichiers lanceraient Wine hors du bac à sable.
        let overrides = match spec.get_env(DLL_OVERRIDES) {
            Some(v) if !v.is_empty() => {
                let mut o = OsString::from(format!("{MENUBUILDER_OFF};"));
                o.push(v);
                o
            }
            _ => OsString::from(MENUBUILDER_OFF),
        };
        let env = self.env.iter().chain(spec.env.iter().filter(|(k, _)| k != DLL_OVERRIDES));
        for (k, v) in env.map(|(k, v)| (k.as_str(), v.as_os_str())).chain([(DLL_OVERRIDES, overrides.as_os_str())]) {
            if k.is_empty() || k.contains('=') || k.contains('\0') || v.as_bytes().contains(&0) {
                return Err(format!("variable d'environnement invalide : {k}"));
            }
            a.push(&[OsStr::new("--setenv"), OsStr::new(k), v]);
        }
        let cwd = spec.cwd.as_deref().unwrap_or(&self.home);
        a.push(&[OsStr::new("--chdir"), cwd.as_os_str()]);
        a.push(&[OsStr::new("--"), self.supervisor.as_os_str(), OsStr::new(SUPERVISOR_ARG)]);
        match (&self.wineserver, mount) {
            (Some(ws), Some(_)) => a.push(&[ws.as_os_str()]),
            _ => a.push(&[OsStr::new("-")]),
        }
        if let Some(g) = grace {
            a.push(&[OsStr::new(&format!("{GRACE_ARG}{}", g.as_secs().max(1)))]);
        }
        a.push(&[OsStr::new("--"), spec.program.as_os_str()]);
        a.v.extend(spec.args.iter().cloned());
        Ok(CmdSpec { program: self.bwrap.clone(), args: a.v, env: Vec::new(), cwd: None })
    }

    /// Vérifie que bwrap fonctionne (espaces de noms autorisés) avec les options utilisées.
    pub fn probe_command(&self) -> CmdSpec {
        let mut a = Args::default();
        self.system_args(&mut a);
        a.push(&[OsStr::new("--"), OsStr::new("/usr/bin/true")]);
        CmdSpec { program: self.bwrap.clone(), args: a.v, env: Vec::new(), cwd: None }
    }

    /// Vérifie que bwrap sait monter un overlayfs (bwrap >= 0.10, noyau récent) avec des
    /// répertoires de `scratch` (même système de fichiers que les préfixes).
    pub fn overlay_probe_command(&self, scratch: &Path) -> CmdSpec {
        let mut a = Args::default();
        self.system_args(&mut a);
        let (l, u, w) = (scratch.join("l"), scratch.join("u"), scratch.join("w"));
        a.push(&[OsStr::new("--overlay-src"), l.as_os_str()]);
        a.push(&[OsStr::new("--overlay"), u.as_os_str(), w.as_os_str(), OsStr::new("/tmp/osmose-overlay")]);
        a.push(&[OsStr::new("--"), OsStr::new("/usr/bin/true")]);
        CmdSpec { program: self.bwrap.clone(), args: a.v, env: Vec::new(), cwd: None }
    }
}

/// Attend la fin de `child` au plus `timeout` ; `None` si elle n'est pas venue.
fn wait_for(child: &mut std::process::Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return Some(st),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(50)),
            _ => return None,
        }
    }
}

/// Option du superviseur : attente bornée du wineserver (`--grace=<secondes>`).
pub const GRACE_ARG: &str = "--grace=";

/// Sous-commande `__sandbox <wineserver|-> [--grace=<s>] -- <programme> [args…]`, exécutée dans
/// le bac à sable : lance le programme, attend sa fin puis celle du wineserver (`wineserver -w`,
/// qui enregistre le registre), et renvoie le code du programme. Avec `--grace`, l'attente du
/// wineserver est bornée : un processus Windows resté bloqué est arrêté (`wineserver -k`).
pub fn supervise(args: &[OsString]) -> i32 {
    use std::process::{Command, Stdio};
    let usage = || {
        eprintln!(
            "osmose-winrun : usage interne : {SUPERVISOR_ARG} <wineserver|-> [{GRACE_ARG}<s>] -- <programme> [args…]"
        );
        2
    };
    let Some(ws) = args.first() else {
        return usage();
    };
    let mut rest = &args[1..];
    let mut grace = None;
    if let Some(g) = rest.first().and_then(|a| a.to_str()).and_then(|a| a.strip_prefix(GRACE_ARG)) {
        match g.parse::<u64>() {
            Ok(n) if n > 0 => grace = Some(Duration::from_secs(n)),
            _ => return usage(),
        }
        rest = &rest[1..];
    }
    if rest.first().is_none_or(|s| s != "--") || rest.len() < 2 {
        return usage();
    }
    let code = match Command::new(&rest[1]).args(&rest[2..]).status() {
        Ok(st) => crate::wine::exit_code(st),
        Err(e) => {
            eprintln!("osmose-winrun : impossible de lancer {} : {e}", Path::new(&rest[1]).display());
            127
        }
    };
    if ws == "-" {
        return code;
    }
    let quiet = |c: &mut Command| {
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    };
    let mut wait = Command::new(ws);
    wait.arg("-w");
    quiet(&mut wait);
    let Ok(mut child) = wait.spawn() else {
        return code;
    };
    match grace {
        None => {
            let _ = child.wait();
        }
        Some(g) => {
            if wait_for(&mut child, g).is_none() {
                eprintln!(
                    "osmose-winrun : des processus Windows restent actifs {} s après la fin de la commande : arrêt.",
                    g.as_secs()
                );
                let mut kill = Command::new(ws);
                kill.arg("-k");
                quiet(&mut kill);
                let _ = kill.status();
                if wait_for(&mut child, Duration::from_secs(10)).is_none() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }
    code
}

/// Première ligne d'erreur de bwrap (`bwrap: …`) dans une sortie d'erreur, nettoyée.
pub fn bwrap_error(stderr: &str) -> Option<String> {
    stderr.lines().find(|l| l.starts_with("bwrap: ")).map(|l| l.chars().filter(|c| !c.is_control()).take(300).collect())
}

#[cfg(test)]
mod tests;
