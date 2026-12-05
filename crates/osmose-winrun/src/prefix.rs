//! Préfixes Wine et isolation.
//!
//! Deux dispositions coexistent sous `paths::wine_prefixes_dir()` :
//! - **complète** (historique, ou si l'overlay est indisponible) : `<app_id>/` est un préfixe
//!   Wine entier (`drive_c`, `system.reg`…), monté en lecture-écriture dans le bac à sable ;
//! - **partagée** (nouvelles applications) : un modèle par version de Wine et architecture,
//!   `template-<version>-<arch>/` (créé une fois par `wineboot --init` dans le bac à sable,
//!   jamais modifié ensuite), et par application `<app_id>/upper` + `<app_id>/work` (couche
//!   d'écriture overlayfs) et `<app_id>/lower` (nom du modèle). Dans le bac à sable, le modèle
//!   et la couche sont superposés sur `<app_id>/`, qui est le `WINEPREFIX` : seules les
//!   différences occupent de la place.
//!
//! Le nom d'un modèle n'est jamais un identifiant d'application valide (il contient `.` ou
//! `_`), donc jamais confondu avec une application. Quand la version de Wine change, les
//! applications existantes gardent leur modèle (Wine met le préfixe à jour comme d'habitude,
//! dans la couche de l'application) ; les nouvelles utilisent le nouveau modèle ; un modèle que
//! plus aucune application n'utilise est supprimé.
//!
//! Verrous (`<préfixes>/.locks/`) : une seule exécution à la fois par application (chaque bac à
//! sable a son propre `/tmp`, donc son propre wineserver : deux exécutions simultanées
//! corrompraient le registre), verrou partagé sur le modèle utilisé, verrou exclusif pour
//! créer ou supprimer des modèles. La création d'un modèle (`wineboot --init`) est bornée dans
//! le temps ([`wineboot_limit`]) ; une autre exécution qui attend ce verrou est prévenue et
//! n'attend pas indéfiniment.
//!
//! Un modèle n'est conservé que sur preuve positive : registre complet **et** profil de
//! l'utilisateur déclaré (`ProfileList\S-1-5-21-…`), écrit par wineboot à la toute fin de la
//! préparation ; un modèle qui ne l'a pas (création interrompue, version précédente
//! d'osmose-winrun) est recréé dès qu'aucune application ne l'utilise.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions, TryLockError};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::appid;
use crate::fsutil::{ensure_private_dir, write_atomic};
use crate::log::LogFile;
use crate::sandbox::{self, PrefixMount, Sandbox, WINESERVER_GRACE};
use crate::wine::{CmdSpec, Runner, base_env};

/// Répertoire des verrous (nom invalide comme identifiant d'application).
pub const LOCKS_DIR: &str = ".locks";
/// Fichier (dans `<app_id>/`) qui nomme le modèle d'une application à préfixe partagé.
pub const LOWER_FILE: &str = "lower";
/// Marqueur d'un modèle complet.
pub const TEMPLATE_MARKER: &str = ".osmose-template-complete";
/// Emplacements connus de `wineserver`.
pub const WINESERVER_CANDIDATES: &[&str] =
    &["/usr/bin/wineserver", "/usr/lib/wine/wineserver64", "/usr/lib/wine/wineserver"];

/// Message : préfixe partagé sans bac à sable.
pub const OVERLAY_NEEDS_SANDBOX: &str = "Cette application utilise un préfixe Wine partagé, qui ne fonctionne \
     que dans le bac à sable des programmes Windows ; celui-ci a été désactivé par l'administrateur.";

/// Isolation des processus Wine.
#[derive(Debug, Clone)]
pub enum Isolation {
    /// Désactivée par root (`[wine] sandbox = false`).
    Off,
    /// Bac à sable bubblewrap.
    Bwrap(Box<Sandbox>),
    /// Activée mais impossible à préparer (message technique).
    Broken(String),
}

fn is_executable(p: &Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

impl Isolation {
    /// Réglage du système (`/etc/osmose/osmose.toml`) et environnement du processus.
    pub fn standard() -> Self {
        if !sandbox::sandbox_enabled(Path::new(osmose_proto::paths::SYSTEM_CONFIG)) {
            return Self::Off;
        }
        let supervisor = match std::env::current_exe().and_then(std::fs::canonicalize) {
            Ok(p) => p,
            Err(e) => return Self::Broken(format!("chemin d'osmose-winrun introuvable ({e})")),
        };
        let wineserver = WINESERVER_CANDIDATES.iter().map(PathBuf::from).find(|p| is_executable(p));
        match Sandbox::from_env(supervisor, wineserver) {
            Ok(sb) => Self::Bwrap(Box::new(sb)),
            Err(e) => Self::Broken(e),
        }
    }

    pub fn sandboxed(&self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Vérifie que le bac à sable fonctionne (bwrap présent, espaces de noms autorisés).
    pub fn check(&self) -> Result<(), String> {
        let sb = match self {
            Self::Off => return Ok(()),
            Self::Broken(e) => return Err(sandbox::unavailable_fr(e)),
            Self::Bwrap(sb) => sb,
        };
        if !is_executable(&sb.bwrap) {
            return Err(sandbox::unavailable_fr(&format!("{} est absent", sb.bwrap.display())));
        }
        // Documents et Téléchargements doivent exister : le dossier personnel est en lecture
        // seule dans le bac à sable (seuls ces dossiers de données y sont modifiables).
        sandbox::ensure_user_dirs(&sb.home);
        match output_with_timeout(&sb.probe_command(), Duration::from_secs(15)) {
            Ok((0, _, _)) => Ok(()),
            Ok((code, _, err)) => {
                let detail = sandbox::bwrap_error(&err).unwrap_or_else(|| format!("bwrap a échoué (code {code})"));
                Err(sandbox::unavailable_fr(&detail))
            }
            Err(e) => Err(sandbox::unavailable_fr(&format!("bwrap ne démarre pas ({e})"))),
        }
    }

    /// Commande à exécuter pour `spec` (enveloppée par bwrap si le bac à sable est actif).
    /// Les processus Windows lancés par le programme peuvent lui survivre (lanceurs de jeux) :
    /// le bac à sable dure tant qu'il en reste.
    pub fn wrap(&self, spec: &CmdSpec, mount: Option<&PrefixMount>, extra_ro: &[PathBuf]) -> Result<CmdSpec, String> {
        self.wrap_with(spec, mount, extra_ro, None)
    }

    /// Comme [`Isolation::wrap`] pour une commande d'administration du préfixe (`wineboot`,
    /// `reg`, `winecfg`, `winetricks`) : une fois la commande terminée, les processus Wine
    /// restants ont [`WINESERVER_GRACE`] pour se terminer, puis sont arrêtés.
    pub fn wrap_admin(&self, spec: &CmdSpec, mount: Option<&PrefixMount>) -> Result<CmdSpec, String> {
        self.wrap_with(spec, mount, &[], Some(WINESERVER_GRACE))
    }

    /// Comme [`Isolation::wrap`] pour `wineboot --init` (création d'un modèle de préfixe) : aucune
    /// attente bornée du wineserver après la fin de la commande, la durée totale n'étant limitée
    /// que par l'appelant ([`wineboot_limit`]). Wine n'attend que 5 minutes la fin de la
    /// préparation : au-delà (arm64 émulé, machine lente), le wineboot extérieur se termine alors
    /// que le wineboot intérieur prépare encore le profil ; arrêter les processus Wine restants
    /// après [`WINESERVER_GRACE`] perdrait le modèle.
    pub fn wrap_init(&self, spec: &CmdSpec, mount: Option<&PrefixMount>) -> Result<CmdSpec, String> {
        self.wrap_with(spec, mount, &[], None)
    }

    fn wrap_with(
        &self,
        spec: &CmdSpec,
        mount: Option<&PrefixMount>,
        extra_ro: &[PathBuf],
        grace: Option<Duration>,
    ) -> Result<CmdSpec, String> {
        match self {
            Self::Off if matches!(mount, Some(PrefixMount::Overlay { .. })) => Err(OVERLAY_NEEDS_SANDBOX.into()),
            Self::Off => Ok(spec.clone()),
            Self::Broken(e) => Err(sandbox::unavailable_fr(e)),
            Self::Bwrap(sb) => sb.command_with(spec, mount, extra_ro, grace),
        }
    }

    pub fn sandbox(&self) -> Option<&Sandbox> {
        match self {
            Self::Bwrap(sb) => Some(sb),
            _ => None,
        }
    }
}

/// Exécute `spec` (sortie et erreur capturées, bornées à 64 Kio) avec un délai maximal.
pub fn output_with_timeout(spec: &CmdSpec, timeout: Duration) -> std::io::Result<(i32, String, String)> {
    use std::io::Read;
    let mut child = spec.to_command().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let t_out = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.take(64 * 1024).read_to_end(&mut s);
        }
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(e) = err.as_mut() {
            let _ = e.take(64 * 1024).read_to_end(&mut s);
        }
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "délai dépassé"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = String::from_utf8_lossy(&t_out.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&t_err.join().unwrap_or_default()).into_owned();
    Ok((crate::wine::exit_code(status), out, err))
}

/// Version de Wine (`wine --version`, dans le bac à sable s'il est actif).
pub fn wine_version(iso: &Isolation, wine: &Path) -> Option<String> {
    let spec = iso.wrap(&CmdSpec::new(wine).arg("--version"), None, &[]).ok()?;
    let (code, out, _) = output_with_timeout(&spec, Duration::from_secs(20)).ok()?;
    let v: String = out.trim().chars().filter(|c| !c.is_control()).take(80).collect();
    (code == 0 && !v.is_empty()).then_some(v)
}

/// Nom du modèle pour une version de Wine et une architecture.
pub fn template_name(version: &str, arch: &str) -> String {
    let clean = |s: &str, max: usize| {
        let mut out = String::new();
        for c in s.chars() {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-') {
                out.push(c);
            } else if !out.ends_with('_') {
                out.push('_');
            }
        }
        let out: String = out.trim_matches(|c| c == '_' || c == '-' || c == '.').chars().take(max).collect();
        if out.is_empty() { "inconnu".to_string() } else { out }
    };
    let mut name = format!("template-{}-{}", clean(version, 64), clean(arch, 16));
    if appid::is_valid(&name) {
        // Jamais un identifiant d'application.
        name.push('_');
    }
    name
}

/// Nom de modèle acceptable (lu depuis `<app_id>/lower`).
pub fn valid_template_name(s: &str) -> bool {
    s.starts_with("template-")
        && s.len() <= 100
        && !s.contains("..")
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
        && !appid::is_valid(s)
}

/// Disposition d'un répertoire d'application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    /// Rien d'utilisable : nouvelle application.
    New,
    /// Préfixe complet.
    Full,
    /// Préfixe partagé : nom du modèle (peut être absent ou invalide : à reconstruire).
    Overlay { template: Option<String> },
}

///
/// Un préfixe complet est reconnu **en premier** : un programme y a tout accès en écriture et
/// pourrait y créer `lower`/`upper` ; il ne doit jamais pouvoir le transformer en préfixe
/// partagé (dont `upper` serait alors un lien vers un dossier protégé). Le répertoire d'un
/// préfixe partagé n'est, lui, jamais visible dans le bac à sable (seule la superposition l'est).
pub fn layout(dir: &Path) -> Layout {
    if ["system.reg", "drive_c", "dosdevices"].iter().any(|n| std::fs::symlink_metadata(dir.join(n)).is_ok()) {
        return Layout::Full;
    }
    if let Ok(meta) = std::fs::symlink_metadata(dir.join(LOWER_FILE))
        && meta.is_file()
    {
        let name = std::fs::read_to_string(dir.join(LOWER_FILE)).ok().filter(|_| meta.len() <= 256);
        let name = name.map(|n| n.trim().to_string()).filter(|n| valid_template_name(n));
        return Layout::Overlay { template: name };
    }
    if std::fs::symlink_metadata(dir.join("upper")).is_ok() {
        return Layout::Overlay { template: None };
    }
    Layout::New
}

/// `path` est-il un vrai répertoire (pas un lien symbolique) ? Créé (0700) s'il est absent.
fn real_dir(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => Err(format!("Préfixe Wine refusé : {} n'est pas un répertoire ordinaire.", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(path).map_err(|e| format!("Préfixe Wine indisponible : {e}."))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("Préfixe Wine indisponible : {e}."))
        }
        Err(e) => Err(format!("Préfixe Wine indisponible : {e}.")),
    }
}

/// Ouvre (crée) un fichier de verrou 0600, sans suivre de lien symbolique.
fn lock_file(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| format!("Verrou {} indisponible : {e}.", path.display()))
}

/// Préfixe prêt pour une exécution ; les verrous sont tenus tant que la valeur vit.
#[derive(Debug)]
pub struct Prepared {
    pub mount: PrefixMount,
    /// Préfixe neuf (les correctifs mémorisés doivent être réappliqués).
    pub fresh: bool,
    _guards: Vec<File>,
}

impl Prepared {
    pub fn wineprefix(&self) -> &Path {
        self.mount.wineprefix()
    }
}

/// Répertoire des préfixes.
pub struct Prefixes<'a> {
    /// Racine (canonique une fois créée).
    pub root: PathBuf,
    pub iso: &'a Isolation,
    pub runner: &'a dyn Runner,
    pub wine: &'a Path,
    /// Architecture (nom du modèle).
    pub arch: &'a str,
    /// Dossier des journaux (`wine-logs`) : sortie de `wineboot --init` dans
    /// `<modèle>.log`. Sans dossier, la sortie est celle du processus.
    pub logs: Option<PathBuf>,
    /// Durée maximale de `wineboot --init` ([`wineboot_limit`]).
    pub wineboot_limit: Duration,
    /// Attente maximale du verrou des modèles ([`template_lock_wait`]).
    pub lock_wait: Duration,
}

/// Message affiché pendant la création du modèle (`wineboot --init`), dont la durée dépend de
/// l'architecture : environ 2 minutes sur amd64 et 14 sur arm64 dans les VM de test émulées
/// (premier lancement complet), moins sur une vraie machine.
pub fn preparing_fr(arch: &str) -> String {
    let duration = match arch {
        "aarch64" | "arm64" => "de quelques minutes à un quart d'heure sur une machine lente",
        _ => "une à quelques minutes",
    };
    format!("Préparation de Wine pour cet utilisateur (une seule fois ; {duration})…")
}

/// Durée maximale de `wineboot --init` : bien au-delà d'une préparation normale (environ une
/// minute sur amd64, plusieurs minutes émulée sur arm64), mais jamais un verrou tenu sans fin.
pub fn wineboot_limit(arch: &str) -> Duration {
    match arch {
        "aarch64" | "arm64" => Duration::from_secs(45 * 60),
        _ => Duration::from_secs(20 * 60),
    }
}

/// Attente maximale du verrou des modèles (tenu par la préparation d'une autre exécution).
pub fn template_lock_wait(arch: &str) -> Duration {
    wineboot_limit(arch) + Duration::from_secs(5 * 60)
}

/// Prend le verrou exclusif `file` en attendant au plus `limit` ; `notify` est appelé une fois
/// si le verrou est déjà tenu.
fn lock_waiting(file: &File, limit: Duration, notify: &dyn Fn(&str)) -> Result<(), String> {
    let start = Instant::now();
    let mut told = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(format!("Verrou des modèles indisponible : {e}.")),
        }
        if !told {
            notify(
                "Wine est en cours de préparation pour une autre application Windows : \
                 attente de la fin de cette préparation…",
            );
            told = true;
        }
        if start.elapsed() >= limit {
            return Err(format!(
                "La préparation de Wine par une autre application Windows dure depuis plus de {} minutes : \
                 fermez les applications Windows en cours, puis réessayez.",
                limit.as_secs() / 60
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Message : application déjà en cours d'exécution.
pub fn busy_fr(app_id: &str) -> String {
    format!(
        "L'application « {app_id} » est déjà en cours d'exécution (ou un correctif lui est appliqué) : \
         fermez-la, puis réessayez."
    )
}

impl<'a> Prefixes<'a> {
    pub fn new(
        root: &Path,
        iso: &'a Isolation,
        runner: &'a dyn Runner,
        wine: &'a Path,
        arch: &'a str,
    ) -> Result<Self, String> {
        ensure_private_dir(root, 0o700)
            .map_err(|e| format!("Préfixes Wine indisponibles ({}) : {e}.", root.display()))?;
        let root = std::fs::canonicalize(root).map_err(|e| format!("Préfixes Wine indisponibles : {e}."))?;
        Ok(Self {
            root,
            iso,
            runner,
            wine,
            arch,
            logs: None,
            wineboot_limit: wineboot_limit(arch),
            lock_wait: template_lock_wait(arch),
        })
    }

    /// Journalise la création des modèles dans `dir` (`<modèle>.log`).
    pub fn with_logs(mut self, dir: &Path) -> Self {
        self.logs = Some(dir.to_path_buf());
        self
    }

    fn locks(&self) -> Result<PathBuf, String> {
        let d = self.root.join(LOCKS_DIR);
        ensure_private_dir(&d, 0o700).map_err(|e| format!("Verrous indisponibles : {e}."))?;
        Ok(d)
    }

    /// Prépare le préfixe de `app_id` (création si besoin) et prend les verrous.
    pub fn prepare(&self, app_id: &str, notify: &dyn Fn(&str)) -> Result<Prepared, String> {
        if !appid::is_valid(app_id) {
            return Err(format!("Identifiant d'application invalide : « {app_id} »."));
        }
        let dir = self.root.join(app_id);
        let current = layout(&dir);
        if !self.iso.sandboxed() {
            // Sans bac à sable : comportement historique (préfixe complet, sans verrou).
            if matches!(current, Layout::Overlay { .. }) {
                return Err(OVERLAY_NEEDS_SANDBOX.into());
            }
            ensure_private_dir(&dir, 0o700).map_err(|e| format!("Préfixe Wine indisponible : {e}."))?;
            return Ok(Prepared {
                mount: PrefixMount::Full { path: dir },
                fresh: current == Layout::New,
                _guards: vec![],
            });
        }
        let locks = self.locks()?;
        let app_lock = lock_file(&locks.join(format!("app-{app_id}.lock")))?;
        match app_lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(busy_fr(app_id)),
            Err(TryLockError::Error(e)) => return Err(format!("Verrou de « {app_id} » indisponible : {e}.")),
        }
        let mut guards = vec![app_lock];
        match current {
            Layout::Full => {
                real_dir(&dir)?;
                Ok(Prepared { mount: PrefixMount::Full { path: dir }, fresh: false, _guards: guards })
            }
            Layout::New if !self.overlay_supported() => {
                real_dir(&dir)?;
                Ok(Prepared { mount: PrefixMount::Full { path: dir }, fresh: true, _guards: guards })
            }
            Layout::New | Layout::Overlay { .. } => {
                let all = lock_file(&locks.join("templates.lock"))?;
                lock_waiting(&all, self.lock_wait, notify)?;
                let template = match &current {
                    Layout::Overlay { template: Some(t) } if template_ready(&self.root.join(t)) => t.clone(),
                    // Nouvelle application, modèle disparu ou incomplet : modèle actuel.
                    _ => self.ensure_current_template(&locks, notify)?,
                };
                for d in [&dir, &dir.join("upper"), &dir.join("work"), &self.root.join(&template)] {
                    real_dir(d)?;
                }
                if current != (Layout::Overlay { template: Some(template.clone()) }) {
                    write_atomic(&dir.join(LOWER_FILE), format!("{template}\n").as_bytes(), 0o600)
                        .map_err(|e| format!("Préfixe Wine indisponible : {e}."))?;
                }
                let t_lock = lock_file(&locks.join(format!("{template}.lock")))?;
                t_lock.lock_shared().map_err(|e| format!("Verrou du modèle indisponible : {e}."))?;
                guards.push(t_lock);
                self.collect_templates(&locks, &template);
                drop(all);
                let mount = PrefixMount::Overlay {
                    lower: self.root.join(&template),
                    upper: dir.join("upper"),
                    work: dir.join("work"),
                    dest: dir,
                };
                Ok(Prepared { mount, fresh: current == Layout::New, _guards: guards })
            }
        }
    }

    /// bwrap sait-il monter un overlayfs ici (bwrap >= 0.10, noyau, système de fichiers) ?
    pub fn overlay_supported(&self) -> bool {
        let Some(sb) = self.iso.sandbox() else {
            return false;
        };
        let Ok(locks) = self.locks() else {
            return false;
        };
        let scratch = locks.join(format!("overlay-probe-{}", std::process::id()));
        let _ = remove_tree(&scratch);
        let made = ["l", "u", "w"].iter().all(|d| ensure_private_dir(&scratch.join(d), 0o700).is_ok());
        let ok = made
            && matches!(
                output_with_timeout(&sb.overlay_probe_command(&scratch), Duration::from_secs(15)),
                Ok((0, _, _))
            );
        let _ = remove_tree(&scratch);
        ok
    }

    /// Crée le modèle de la version de Wine actuelle s'il n'existe pas ou s'il est incomplet
    /// (verrou des modèles tenu).
    fn ensure_current_template(&self, locks: &Path, notify: &dyn Fn(&str)) -> Result<String, String> {
        let version = wine_version(self.iso, self.wine).ok_or_else(|| {
            "Impossible de déterminer la version de Wine (wine --version a échoué dans le bac à sable).".to_string()
        })?;
        let name = template_name(&version, self.arch);
        let dir = self.root.join(&name);
        if template_ready(&dir) {
            return Ok(name);
        }
        // Modèle incomplet (création interrompue, ou accepté sans preuve par une version
        // précédente) : recréé, sauf si une application s'en sert en ce moment.
        let t_lock = lock_file(&locks.join(format!("{name}.lock")))?;
        match t_lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err("Le modèle Wine de cet utilisateur est incomplet et une application Windows s'en sert \
                     encore : fermez les applications Windows en cours, puis réessayez."
                    .into());
            }
            Err(TryLockError::Error(e)) => return Err(format!("Verrou du modèle indisponible : {e}.")),
        }
        if dir.join(TEMPLATE_MARKER).exists() {
            eprintln!("osmose-winrun : modèle {name} incomplet ({}) : recréé.", PrefixState::inspect(&dir).describe());
        }
        remove_tree(&dir).map_err(|e| format!("Modèle Wine incomplet impossible à supprimer : {e}."))?;
        ensure_private_dir(&dir, 0o700).map_err(|e| format!("Modèle Wine impossible à créer : {e}."))?;
        notify(&preparing_fr(self.arch));
        let spec = base_env(CmdSpec::new(self.wine), &dir)
            // Pas d'installation de Mono/Gecko (fenêtres de dialogue, téléchargements).
            .env("WINEDLLOVERRIDES", "mscoree,mshtml=")
            .arg("wineboot")
            .arg("--init");
        let mount = PrefixMount::Full { path: dir.clone() };
        let cmd = self.iso.wrap_init(&spec, Some(&mount))?;
        // Sortie de wineboot conservée dans un journal (diagnostic d'un échec, ex. arm64).
        let mut log = self.logs.as_deref().and_then(|d| LogFile::open(d, &name).ok());
        if let Some(l) = log.as_mut() {
            let now = crate::app::utc_timestamp(std::time::SystemTime::now());
            let _ = l.line(&format!("=== {now} wineboot --init ({version}) : {} ===", dir.display()));
        }
        let started = Instant::now();
        let run = self.runner.run_bounded(&cmd, log.as_ref().map(|l| l.file()), self.wineboot_limit);
        let code = match run {
            Ok(code) => code,
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                let minutes = self.wineboot_limit.as_secs() / 60;
                if let Some(l) = log.as_mut() {
                    let _ = l.line(&format!("=== wineboot arrêté : plus de {minutes} minutes ==="));
                }
                let _ = remove_tree(&dir);
                let mut msg = format!(
                    "La préparation de Wine (wineboot) a été arrêtée : elle durait depuis plus de {minutes} minutes."
                );
                if let Some(l) = &log {
                    msg.push_str(&format!(" Journal : {}.", l.path().display()));
                }
                return Err(msg);
            }
            Err(e) => {
                let _ = remove_tree(&dir);
                return Err(format!("Impossible de lancer Wine : {e}."));
            }
        };
        let state = PrefixState::inspect(&dir);
        let verdict = judge_wineboot(code, &state);
        if let Some(l) = log.as_mut() {
            let secs = started.elapsed().as_secs();
            let _ = l.line(&format!("=== fin de wineboot : code {code}, {secs} s ; {} ===", state.describe()));
            if let Ok(Some(w)) = &verdict {
                let _ = l.line(w);
            }
        }
        let log_path = log.as_ref().map(|l| l.path().to_path_buf());
        match verdict {
            Ok(None) => {}
            Ok(Some(warning)) => eprintln!("osmose-winrun : {warning}"),
            Err(detail) => {
                let _ = remove_tree(&dir);
                let mut msg = format!("La préparation de Wine (wineboot) a échoué ({detail}).");
                if let Some(p) = &log_path {
                    for line in crate::log::tail_lines(p, 20) {
                        eprintln!("osmose-winrun | {line}");
                    }
                    msg.push_str(&format!(" Journal : {}.", p.display()));
                }
                return Err(msg);
            }
        }
        write_atomic(&dir.join(TEMPLATE_MARKER), version.as_bytes(), 0o600)
            .map_err(|e| format!("Modèle Wine impossible à finaliser : {e}."))?;
        Ok(name)
    }

    /// Supprime les modèles qu'aucune application n'utilise (ni n'a verrouillés).
    fn collect_templates(&self, locks: &Path, keep: &str) {
        let Ok(rd) = std::fs::read_dir(&self.root) else {
            return;
        };
        let mut used: BTreeSet<String> = BTreeSet::new();
        let mut templates = Vec::new();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if appid::is_valid(&name) {
                if let Layout::Overlay { template: Some(t) } = layout(&e.path()) {
                    used.insert(t);
                }
            } else if valid_template_name(&name) && e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                templates.push(name);
            }
        }
        for t in templates {
            if t == keep || used.contains(&t) {
                continue;
            }
            let Ok(f) = lock_file(&locks.join(format!("{t}.lock"))) else {
                continue;
            };
            if f.try_lock().is_ok() {
                let _ = remove_tree(&self.root.join(&t));
            }
        }
    }
}

/// Contenu d'un préfixe après `wineboot --init`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefixState {
    pub system_reg: bool,
    pub user_reg: bool,
    pub userdef_reg: bool,
    /// `drive_c/windows/system32` (répertoire).
    pub system32: bool,
    /// Profil de l'utilisateur déclaré dans `system.reg` (`ProfileList\S-1-5-21-…` avec
    /// `ProfileImagePath`) : écrit par wineboot à la toute fin de la préparation du préfixe,
    /// après l'installation de `wine.inf` ; preuve que la préparation est allée à son terme.
    pub profile: bool,
}

/// Taille maximale de `system.reg` examinée (quelques Mio en pratique).
const MAX_SYSTEM_REG: u64 = 256 * 1024 * 1024;

/// `system.reg` déclare-t-il le profil de l'utilisateur (voir [`PrefixState::profile`]) ?
fn declares_user_profile(path: &Path) -> bool {
    use std::io::{BufRead, Read};
    let Ok(f) = OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC).open(path)
    else {
        return false;
    };
    const KEY: &str = r"[Software\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList\\S-1-5-21-";
    let (mut in_key, mut at_start) = (false, true);
    let mut line = Vec::with_capacity(4096);
    let mut reader = std::io::BufReader::new(f.take(MAX_SYSTEM_REG));
    loop {
        line.clear();
        // Morceaux bornés : seul le début de chaque ligne compte.
        match (&mut reader).take(4096).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return false,
            Ok(_) => {}
        }
        if at_start {
            if line.first() == Some(&b'[') {
                in_key = line.starts_with(KEY.as_bytes());
            } else if in_key && line.starts_with(b"\"ProfileImagePath\"=\"") {
                return true;
            }
        }
        at_start = line.ends_with(b"\n");
    }
}

/// Modèle utilisable : marqueur de fin de création et préfixe complet.
pub fn template_ready(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join(TEMPLATE_MARKER)).map(|m| m.is_file()).unwrap_or(false)
        && PrefixState::inspect(dir).complete()
}

impl PrefixState {
    /// Examine `dir` sans suivre de lien symbolique.
    pub fn inspect(dir: &Path) -> Self {
        let file =
            |n: &str| std::fs::symlink_metadata(dir.join(n)).map(|m| m.is_file() && m.len() > 0).unwrap_or(false);
        Self {
            system_reg: file("system.reg"),
            user_reg: file("user.reg"),
            userdef_reg: file("userdef.reg"),
            system32: std::fs::symlink_metadata(dir.join("drive_c/windows/system32"))
                .map(|m| m.is_dir())
                .unwrap_or(false),
            profile: declares_user_profile(&dir.join("system.reg")),
        }
    }

    /// Registre, dossier système et profil de l'utilisateur présents.
    pub fn complete(&self) -> bool {
        self.system_reg && self.user_reg && self.userdef_reg && self.system32 && self.profile
    }

    /// Description française (journal, message d'erreur).
    pub fn describe(&self) -> String {
        let s = |present: bool| if present { "présent" } else { "absent" };
        format!(
            "system.reg {}, user.reg {}, userdef.reg {}, drive_c/windows/system32 {}, profil utilisateur {}",
            s(self.system_reg),
            s(self.user_reg),
            s(self.userdef_reg),
            s(self.system32),
            s(self.profile)
        )
    }
}

/// Le modèle créé par `wineboot --init` est-il utilisable ? `Ok(None)` : oui ; `Ok(Some(avis))` :
/// oui malgré un code de sortie non nul (sortie normale, pas un signal) parce que le préfixe
/// porte la preuve que la préparation est allée à son terme ([`PrefixState::complete`] : le
/// profil de l'utilisateur, écrit en dernier) ; `Err(détail)` : non (modèle supprimé). Un code
/// non nul sans cette preuve (plantage, préparation interrompue) est toujours un échec.
pub fn judge_wineboot(code: i32, state: &PrefixState) -> Result<Option<String>, String> {
    match code {
        0 if state.complete() => Ok(None),
        1..=125 if state.complete() => Ok(Some(format!(
            "wineboot a renvoyé le code {code}, mais le préfixe est complet ({}) : modèle conservé.",
            state.describe()
        ))),
        _ => Err(format!("code {code} ; {}", state.describe())),
    }
}

/// Supprime une arborescence (rend d'abord parcourables les répertoires sans droits, comme
/// `work/work` d'overlayfs). Ne suit jamais de lien symbolique.
pub fn remove_tree(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(m) if !m.is_dir() => return std::fs::remove_file(path),
        Ok(_) => {}
    }
    fn open_up(dir: &Path, depth: usize) {
        if depth > 64 {
            return;
        }
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    open_up(&e.path(), depth + 1);
                }
            }
        }
    }
    if std::fs::remove_dir_all(path).is_ok() {
        return Ok(());
    }
    open_up(path, 0);
    std::fs::remove_dir_all(path)
}

/// Exécute des commandes Wine d'un préfixe dans l'isolation (pour `apply_fix`).
pub struct IsolatedRunner<'a> {
    pub inner: &'a dyn Runner,
    pub iso: &'a Isolation,
    pub mount: &'a PrefixMount,
}

impl Runner for IsolatedRunner<'_> {
    fn run(&self, cmd: &CmdSpec) -> std::io::Result<i32> {
        let wrapped = self.iso.wrap_admin(cmd, Some(self.mount)).map_err(std::io::Error::other)?;
        self.inner.run(&wrapped)
    }
}

/// Chemin, dans le bac à sable, d'un programme situé dans la couche d'écriture d'une
/// application (`<préfixes>/<id>/upper/drive_c/…` → `<préfixes>/<id>/drive_c/…`).
pub fn sandbox_path(root: &Path, exe: &Path) -> PathBuf {
    let Ok(rel) = exe.strip_prefix(root) else {
        return exe.to_path_buf();
    };
    let mut c = rel.components();
    match (c.next(), c.next()) {
        (Some(id), Some(upper))
            if upper.as_os_str() == "upper" && appid::is_valid(&id.as_os_str().to_string_lossy()) =>
        {
            root.join(id).join(c.as_path())
        }
        _ => exe.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn template_names_are_never_app_ids() {
        assert_eq!(
            template_name("wine-10.0 (Debian 10.0~repack-6)", "x86_64"),
            "template-wine-10.0_Debian_10.0_repack-6-x86_64"
        );
        assert_eq!(template_name("wine-11.0", "aarch64"), "template-wine-11.0-aarch64");
        assert_eq!(template_name("wine-11", "aarch64"), "template-wine-11-aarch64_");
        assert_eq!(template_name("", "x86_64"), "template-inconnu-x86_64");
        assert_eq!(template_name("../../etc", "x86_64"), "template-etc-x86_64");
        for v in ["wine-10.0 (Debian 10.0~repack-6)", "wine-11", "a/b\\c d", &"x".repeat(500)] {
            let n = template_name(v, "x86_64");
            assert!(valid_template_name(&n) && !appid::is_valid(&n), "{n}");
        }
        for bad in ["template-../x", "templat-x.y", "template-a/b", "template-abc", "template-x y.z"] {
            assert!(!valid_template_name(bad), "{bad}");
        }
    }

    #[test]
    fn layouts_are_recognised() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("app");
        assert_eq!(layout(&d), Layout::New);
        std::fs::create_dir_all(d.join("drive_c")).unwrap();
        assert_eq!(layout(&d), Layout::Full);
        let o = t.path().join("over");
        std::fs::create_dir_all(o.join("upper")).unwrap();
        assert_eq!(layout(&o), Layout::Overlay { template: None });
        std::fs::write(o.join(LOWER_FILE), "template-wine-10.0-x86_64\n").unwrap();
        assert_eq!(layout(&o), Layout::Overlay { template: Some("template-wine-10.0-x86_64".into()) });
        std::fs::write(o.join(LOWER_FILE), "../../.ssh\n").unwrap();
        assert_eq!(layout(&o), Layout::Overlay { template: None }, "nom invalide : modèle à reconstruire");
        // Un programme d'un préfixe complet qui y crée `lower` et `upper` ne le change pas de nature.
        std::fs::write(d.join(LOWER_FILE), "template-wine-10.0-x86_64\n").unwrap();
        std::os::unix::fs::symlink(t.path(), d.join("upper")).unwrap();
        assert_eq!(layout(&d), Layout::Full);
        // Lien symbolique à la place d'un répertoire : refusé (jamais suivi).
        let l = t.path().join("lien");
        std::os::unix::fs::symlink(t.path().join("over"), &l).unwrap();
        assert!(real_dir(&l).unwrap_err().contains("ordinaire"));
        real_dir(&t.path().join("neuf")).unwrap();
        assert_eq!(std::fs::metadata(t.path().join("neuf")).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn upper_paths_map_to_the_merged_prefix() {
        let root = Path::new("/h/.local/share/osmose/wine");
        assert_eq!(
            sandbox_path(root, &root.join("jeu/upper/drive_c/Program Files/Jeu/jeu.exe")),
            root.join("jeu/drive_c/Program Files/Jeu/jeu.exe")
        );
        assert_eq!(sandbox_path(root, &root.join("jeu/drive_c/a.exe")), root.join("jeu/drive_c/a.exe"));
        assert_eq!(sandbox_path(root, &root.join("Bad_Id/upper/a.exe")), root.join("Bad_Id/upper/a.exe"));
        assert_eq!(sandbox_path(root, Path::new("/tmp/a.exe")), Path::new("/tmp/a.exe"));
    }

    struct Rec(RefCell<Vec<CmdSpec>>);
    impl Runner for Rec {
        fn run(&self, cmd: &CmdSpec) -> std::io::Result<i32> {
            self.0.borrow_mut().push(cmd.clone());
            Ok(0)
        }
    }

    #[test]
    fn without_sandbox_prefixes_are_full_and_unlocked() {
        let t = tempfile::tempdir().unwrap();
        let rec = Rec(RefCell::new(vec![]));
        let iso = Isolation::Off;
        let p = Prefixes::new(&t.path().join("wine"), &iso, &rec, Path::new("/usr/bin/wine"), "x86_64").unwrap();
        let a = p.prepare("jeu", &|_| {}).unwrap();
        assert!(a.fresh);
        assert_eq!(a.mount, PrefixMount::Full { path: p.root.join("jeu") });
        std::fs::create_dir_all(p.root.join("jeu/drive_c")).unwrap();
        let b = p.prepare("jeu", &|_| {}).unwrap();
        assert!(!b.fresh, "deux préparations simultanées : pas de verrou sans bac à sable");
        assert!(!p.root.join(LOCKS_DIR).exists());
        // Préfixe partagé sans bac à sable : refus clair, aucune commande.
        std::fs::create_dir_all(p.root.join("autre/upper")).unwrap();
        assert_eq!(p.prepare("autre", &|_| {}).unwrap_err(), OVERLAY_NEEDS_SANDBOX);
        assert!(p.prepare("../x", &|_| {}).is_err());
        assert!(rec.0.borrow().is_empty());
        // L'isolation désactivée ne modifie pas les commandes, mais refuse un overlay.
        let spec = CmdSpec::new("/usr/bin/wine").arg("x");
        assert_eq!(iso.wrap(&spec, None, &[]).unwrap(), spec);
        let ov = PrefixMount::Overlay { lower: "/l".into(), upper: "/u".into(), work: "/w".into(), dest: "/d".into() };
        assert!(iso.wrap(&spec, Some(&ov), &[]).is_err());
        let broken = Isolation::Broken("x".into());
        assert!(broken.wrap(&spec, None, &[]).unwrap_err().contains("sandbox = false"));
        assert!(broken.check().unwrap_err().contains("/etc/osmose/osmose.toml"));
    }

    /// Faux `wineboot --init` : écrit dans le journal, crée `files` dans le préfixe (`system.reg+`
    /// : registre avec le profil de l'utilisateur), renvoie `code` (ou dépasse le délai).
    struct FakeBoot {
        code: i32,
        files: &'static [&'static str],
        hang: bool,
    }
    impl Runner for FakeBoot {
        fn run(&self, _cmd: &CmdSpec) -> std::io::Result<i32> {
            panic!("la sortie de wineboot doit aller dans le journal");
        }
        fn run_logged(&self, cmd: &CmdSpec, mut log: &File) -> std::io::Result<i32> {
            use std::io::Write;
            assert_eq!(cmd.args, ["wineboot", "--init"]);
            let prefix = PathBuf::from(cmd.get_env("WINEPREFIX").unwrap());
            for f in self.files {
                if f.ends_with('/') {
                    std::fs::create_dir_all(prefix.join(f))?;
                } else if let Some(f) = f.strip_suffix('+') {
                    std::fs::write(prefix.join(f), PROFILE_REG)?;
                } else {
                    std::fs::write(prefix.join(f), b"WINE REGISTRY Version 2\n")?;
                }
            }
            writeln!(log, "wine: failed to start L\"C:\\\\windows\\\\sysarm32\\\\rundll32.exe\": c0000135")?;
            Ok(self.code)
        }
        fn run_bounded(&self, cmd: &CmdSpec, log: Option<&File>, limit: Duration) -> std::io::Result<i32> {
            assert!(limit >= Duration::from_secs(20 * 60), "{limit:?}");
            let code = self.run_logged(cmd, log.expect("journal"))?;
            if self.hang {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "délai dépassé"));
            }
            Ok(code)
        }
    }

    /// Extrait d'un `system.reg` écrit par wineboot (Wine 10) à la fin de la préparation.
    const PROFILE_REG: &[u8] = br#"WINE REGISTRY Version 2
;; All keys relative to \\Machine

[Software\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList] 1796377304
#time=1dd83d3ac2e111a

[Software\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList\\S-1-5-21-0-0-0-1000] 1796377304
#time=1dd83d3ac2e111a
"Flags"=dword:00000000
"ProfileImagePath"="C:\\users\\claire"
"#;

    const COMPLETE: &[&str] = &["system.reg+", "user.reg", "userdef.reg", "drive_c/windows/system32/"];
    const NO_PROFILE: &[&str] = &["system.reg", "user.reg", "userdef.reg", "drive_c/windows/system32/"];

    fn fake_wine(dir: &Path) -> PathBuf {
        let w = dir.join("fake-wine");
        std::fs::write(&w, "#!/bin/sh\necho wine-11.0\n").unwrap();
        std::fs::set_permissions(&w, std::fs::Permissions::from_mode(0o755)).unwrap();
        w
    }

    #[test]
    fn wineboot_output_is_logged_and_its_verdict_depends_on_the_prefix() {
        let t = tempfile::tempdir().unwrap();
        let wine = fake_wine(t.path());
        let logs = t.path().join("wine-logs");
        let iso = Isolation::Off;
        let run_with = |code: i32, files: &'static [&'static str], hang: bool| {
            let boot = FakeBoot { code, files, hang };
            let p = Prefixes::new(&t.path().join("wine"), &iso, &boot, &wine, "aarch64").unwrap().with_logs(&logs);
            assert_eq!(p.wineboot_limit, Duration::from_secs(45 * 60));
            let r = p.ensure_current_template(&p.locks().unwrap(), &|_| {});
            (r, p.root.join("template-wine-11.0-aarch64"))
        };
        let run = |code: i32, files: &'static [&'static str]| run_with(code, files, false);
        let log = logs.join("template-wine-11.0-aarch64.log");
        // Code non nul (sortie normale) mais préfixe complet : modèle conservé, avis journalisé.
        let (r, dir) = run(1, COMPLETE);
        assert_eq!(r.unwrap(), "template-wine-11.0-aarch64");
        assert!(dir.join(TEMPLATE_MARKER).is_file());
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains("wineboot --init (wine-11.0)") && text.contains("sysarm32"), "{text}");
        assert!(text.contains("fin de wineboot : code 1") && text.contains("modèle conservé"), "{text}");
        assert_eq!(std::fs::metadata(&log).unwrap().permissions().mode() & 0o777, 0o600);
        remove_tree(&dir).unwrap();
        // Préfixe incomplet : modèle supprimé, erreur avec le détail et le journal (conservé).
        let (r, dir) = run(1, &["system.reg", "drive_c/windows/system32/"]);
        let e = r.unwrap_err();
        assert!(e.contains("code 1") && e.contains("user.reg absent") && e.contains("Journal :"), "{e}");
        assert!(!dir.exists());
        assert!(std::fs::read_to_string(&log).unwrap().contains("user.reg absent"));
        // Tué par un signal : jamais accepté, même complet.
        let (r, dir) = run(137, COMPLETE);
        assert!(r.unwrap_err().contains("code 137"));
        assert!(!dir.exists());
        // Registre écrit mais préparation inachevée (pas de profil) : refusé, même avec le code 0
        // ou un code de plantage (0xC0000005 → 5).
        for code in [0, 5] {
            let (r, dir) = run(code, NO_PROFILE);
            assert!(r.unwrap_err().contains("profil utilisateur absent"), "{code}");
            assert!(!dir.exists());
        }
        // Délai dépassé : modèle supprimé, message clair, journal conservé.
        let (r, dir) = run_with(0, COMPLETE, true);
        let e = r.unwrap_err();
        assert!(e.contains("arrêtée") && e.contains("45 minutes") && e.contains("Journal :"), "{e}");
        assert!(!dir.exists());
        assert!(std::fs::read_to_string(&log).unwrap().contains("wineboot arrêté"));
        // Succès ordinaire.
        let (r, dir) = run(0, COMPLETE);
        assert!(r.is_ok() && dir.join(TEMPLATE_MARKER).is_file() && template_ready(&dir));
        // Modèle marqué complet par une version précédente mais sans preuve : recréé…
        std::fs::write(dir.join("system.reg"), b"WINE REGISTRY Version 2\n").unwrap();
        assert!(!template_ready(&dir));
        let (r, dir) = run(0, COMPLETE);
        assert!(r.is_ok() && template_ready(&dir));
        // … sauf pendant qu'une application s'en sert (verrou partagé) : refus clair.
        std::fs::write(dir.join("system.reg"), b"WINE REGISTRY Version 2\n").unwrap();
        let held = lock_file(&t.path().join("wine/.locks/template-wine-11.0-aarch64.lock")).unwrap();
        held.lock_shared().unwrap();
        let (r, dir) = run(0, COMPLETE);
        assert!(r.unwrap_err().contains("s'en sert"));
        assert!(dir.join("system.reg").is_file(), "modèle utilisé : jamais supprimé");
        drop(held);
    }

    #[test]
    fn template_lock_waits_are_announced_and_bounded() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("templates.lock");
        let holder = lock_file(&path).unwrap();
        holder.lock().unwrap();
        let waiter = lock_file(&path).unwrap();
        let told = RefCell::new(Vec::new());
        let start = Instant::now();
        let e =
            lock_waiting(&waiter, Duration::from_millis(600), &|m| told.borrow_mut().push(m.to_string())).unwrap_err();
        assert!(start.elapsed() >= Duration::from_millis(600));
        assert!(e.contains("réessayez"), "{e}");
        assert_eq!(told.borrow().len(), 1, "prévenu une seule fois");
        assert!(told.borrow()[0].contains("attente"));
        // Libéré pendant l'attente : pris.
        let t2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(holder);
        });
        lock_waiting(&waiter, Duration::from_secs(10), &|_| {}).unwrap();
        t2.join().unwrap();
        // Libre : pris sans message.
        let other = tempfile::tempdir().unwrap();
        let free = lock_file(&other.path().join("l")).unwrap();
        lock_waiting(&free, Duration::from_secs(1), &|m| panic!("{m}")).unwrap();
        assert_eq!(wineboot_limit("x86_64"), Duration::from_secs(20 * 60));
        assert!(preparing_fr("aarch64").contains("quart d'heure"));
        assert!(!preparing_fr("x86_64").contains("quart d'heure"));
        assert!(preparing_fr("x86_64").starts_with("Préparation de Wine"));
        assert!(template_lock_wait("aarch64") > wineboot_limit("aarch64"));
    }

    #[test]
    fn wineboot_verdicts() {
        let full = PrefixState { system_reg: true, user_reg: true, userdef_reg: true, system32: true, profile: true };
        assert_eq!(judge_wineboot(0, &full), Ok(None));
        assert!(judge_wineboot(1, &full).unwrap().unwrap().contains("code 1"));
        for code in [126, 127, 128 + 9, -1] {
            assert!(judge_wineboot(code, &full).is_err(), "{code}");
        }
        let partial = PrefixState { user_reg: false, ..full };
        assert!(judge_wineboot(0, &partial).unwrap_err().contains("user.reg absent"));
        // Sans la preuve de fin de préparation, aucun code n'est accepté.
        let early = PrefixState { profile: false, ..full };
        for code in [0, 1, 5, 0x35] {
            assert!(judge_wineboot(code, &early).unwrap_err().contains("profil utilisateur absent"), "{code}");
        }
        let t = tempfile::tempdir().unwrap();
        assert!(!PrefixState::inspect(t.path()).complete());
        std::fs::create_dir_all(t.path().join("drive_c/windows")).unwrap();
        std::os::unix::fs::symlink("/usr", t.path().join("drive_c/windows/system32")).unwrap();
        for f in ["system.reg", "user.reg", "userdef.reg"] {
            std::fs::write(t.path().join(f), b"x").unwrap();
        }
        assert!(!PrefixState::inspect(t.path()).system32, "lien symbolique : refusé");
        // Profil : seule la clé de l'utilisateur (S-1-5-21-…) compte, au début d'une ligne.
        let reg = t.path().join("system.reg");
        std::fs::write(&reg, PROFILE_REG).unwrap();
        assert!(declares_user_profile(&reg));
        let system_only = String::from_utf8_lossy(PROFILE_REG).replace("S-1-5-21-0-0-0-1000", "S-1-5-18");
        std::fs::write(&reg, system_only).unwrap();
        assert!(!declares_user_profile(&reg));
        let mut long = vec![b'x'; 10_000];
        long.extend_from_slice(PROFILE_REG.split(|b| *b == b'\n').nth(6).unwrap());
        long.extend_from_slice(b"\n\"ProfileImagePath\"=\"C:\\\\x\"\n");
        std::fs::write(&reg, long).unwrap();
        assert!(!declares_user_profile(&reg), "clé au milieu d'une longue ligne : ignorée");
        long_ok_check(&reg);
        std::fs::remove_file(&reg).unwrap();
        std::os::unix::fs::symlink(t.path().join("ailleurs.reg"), &reg).unwrap();
        std::fs::write(t.path().join("ailleurs.reg"), PROFILE_REG).unwrap();
        assert!(!declares_user_profile(&reg), "lien symbolique : jamais suivi");
    }

    /// La même clé en début de ligne (après une longue ligne) est reconnue.
    fn long_ok_check(reg: &Path) {
        let mut long = vec![b'x'; 10_000];
        long.push(b'\n');
        long.extend_from_slice(PROFILE_REG.split(|b| *b == b'\n').nth(6).unwrap());
        long.extend_from_slice(b"\n\"ProfileImagePath\"=\"C:\\\\x\"\n");
        std::fs::write(reg, long).unwrap();
        assert!(declares_user_profile(reg));
    }

    #[test]
    fn remove_tree_handles_unreadable_dirs_and_never_follows_links() {
        let t = tempfile::tempdir().unwrap();
        let keep = t.path().join("keep");
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::write(keep.join("f"), b"x").unwrap();
        let d = t.path().join("probe");
        std::fs::create_dir_all(d.join("w/work")).unwrap();
        std::os::unix::fs::symlink(&keep, d.join("link")).unwrap();
        std::fs::set_permissions(d.join("w/work"), std::fs::Permissions::from_mode(0o000)).unwrap();
        remove_tree(&d).unwrap();
        assert!(!d.exists());
        assert!(keep.join("f").exists());
        remove_tree(&d).unwrap();
    }

    #[test]
    fn output_with_timeout_captures_and_kills() {
        let spec = CmdSpec::new("/bin/sh").arg("-c").arg("echo out; echo err >&2; exit 3");
        let (code, out, err) = output_with_timeout(&spec, Duration::from_secs(10)).unwrap();
        assert_eq!((code, out.as_str(), err.as_str()), (3, "out\n", "err\n"));
        let slow = CmdSpec::new("/bin/sleep").arg("30");
        let started = Instant::now();
        assert!(output_with_timeout(&slow, Duration::from_millis(200)).is_err());
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
