//! Installation de Wine selon `/usr/share/osmose/wine-sources.toml`.
//!
//! ```toml
//! [amd64]
//! method = "apt"                       # paquets des dépôts Debian
//! packages = ["wine", "wine64", "wine32:i386", "bubblewrap"]
//! foreign_architectures = ["i386"]     # facultatif : seul « i386 » est accepté (amd64)
//!
//! [arm64]
//! method = "archive"                   # .deb contenus dans une archive tar épinglée
//! packages = ["bubblewrap"]            # facultatif : paquets des dépôts installés avec
//! [arm64.archive]
//! url = "https://…/hangover_11.0_debian13_trixie_arm64.tar"
//! sha256 = "…"
//! max_bytes = 268435456
//! [[arm64.archive.members]]
//! name = "hangover-wine_11.0~trixie_arm64.deb"
//! sha256 = "…"
//! package = "hangover-wine"
//!
//! # method = "debs" : .deb épinglés un par un ([[<arch>.debs]] url + sha256).
//! ```
//!
//! Protections (identiques à `packages_install`) : simulation `apt-get -s` d'abord, refus de
//! tout retrait de paquet, noms exacts (`APT::Cmd::Pattern-Only`), puis `--no-remove`.
//! Architecture étrangère : `dpkg --add-architecture i386` seulement si elle manque, index
//! rafraîchis de force ; en cas d'échec, elle est retirée à nouveau si aucun paquet de cette
//! architecture n'est installé.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use osmose_proto::broker::{ActionResult, BrokerAction};
use regex::Regex;
use serde::Deserialize;
use serde_json::json;

use super::Ctx;
use super::packages::{AptPlan, INSTALL_TIMEOUT, apt_error_fr, apt_install, install_success, update_if_stale};
use crate::download::{self, check_https_url};
use crate::fsutil;
use crate::runner::{Cmd, CmdOutput, bin};
use wine_archive::ArchiveMember;

/// Lecteur tar de l'archive Hangover (utilisé seulement ici).
#[path = "wine_archive.rs"]
pub mod wine_archive;

/// Taille maximale d'un .deb téléchargé ou extrait.
pub const MAX_DEB_BYTES: u64 = 512 * 1024 * 1024;
/// Taille maximale acceptée pour `archive.max_bytes`.
pub const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
/// Nombre maximal de .deb / paquets par architecture.
const MAX_ENTRIES: usize = 50;
/// Architectures étrangères acceptées (et seulement sur amd64).
pub const FOREIGN_ARCHITECTURES: &[&str] = &["i386"];
/// `dpkg-query` (paquet dpkg, toujours présent).
pub const DPKG_QUERY: &str = "/usr/bin/dpkg-query";
const UPDATE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const SIMULATE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

static ARCH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9\-]{0,31}$").unwrap());
static SHA_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
static DEB_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9+._~\-]{0,150}\.deb$").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    Apt,
    Debs,
    Archive,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Debs => "debs",
            Self::Archive => "archive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DebSource {
    pub url: String,
    pub sha256: String,
}

/// Archive tar épinglée contenant des .deb.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveSource {
    pub url: String,
    pub sha256: String,
    /// Taille maximale de l'archive (octets) : plafond du téléchargement.
    pub max_bytes: u64,
    pub members: Vec<ArchiveMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchSource {
    pub method: Method,
    #[serde(default)]
    pub packages: Vec<String>,
    #[serde(default)]
    pub debs: Vec<DebSource>,
    #[serde(default)]
    pub archive: Option<ArchiveSource>,
    #[serde(default)]
    pub foreign_architectures: Vec<String>,
}

/// Contenu de `wine-sources.toml` : architecture Debian → source.
pub type WineSources = HashMap<String, ArchSource>;

fn invalid(msg: impl std::fmt::Display) -> String {
    format!("Sources de Wine invalides : {msg}")
}

fn normalize_sha(sha: &mut String, what: &str) -> Result<(), String> {
    *sha = sha.trim().to_ascii_lowercase();
    if SHA_RE.is_match(sha) { Ok(()) } else { Err(invalid(format!("SHA-256 incorrect pour {what}."))) }
}

fn check_packages(packages: &[String]) -> Result<(), String> {
    // Même validation que pour `packages_install` (expression régulière partagée).
    for chunk in packages.chunks(osmose_proto::broker::MAX_PACKAGES) {
        BrokerAction::PackagesInstall { packages: chunk.to_vec() }.validate().map_err(invalid)?;
    }
    Ok(())
}

/// Lit et valide la source de l'architecture `arch`.
pub fn load_source(path: &Path, arch: &str) -> Result<ArchSource, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("Sources de Wine illisibles ({}) : {e}.", path.display()))?;
    let all: WineSources = toml::from_str(&text)
        .map_err(|e| format!("Sources de Wine invalides ({}) : {}", path.display(), e.message()))?;
    let mut src = all
        .get(arch)
        .cloned()
        .ok_or_else(|| format!("Wine n'est pas proposé pour l'architecture « {arch} » sur Osmose."))?;
    if src.packages.len() > MAX_ENTRIES {
        return Err(invalid("trop de paquets."));
    }
    check_packages(&src.packages)?;

    // Architectures étrangères : « i386 » seulement, sur amd64 seulement, sans doublon.
    let mut seen = BTreeSet::new();
    for fa in &src.foreign_architectures {
        if !FOREIGN_ARCHITECTURES.contains(&fa.as_str()) {
            return Err(invalid(format!("architecture étrangère non autorisée : « {fa} ».")));
        }
        if arch != "amd64" {
            return Err(invalid(format!("architecture étrangère « {fa} » impossible sur {arch}.")));
        }
        if !seen.insert(fa.as_str()) {
            return Err(invalid(format!("architecture étrangère « {fa} » en double.")));
        }
    }
    // Un qualificatif `:<arch>` doit désigner l'architecture de la machine, `all` ou une
    // architecture étrangère déclarée.
    for p in &src.packages {
        if let Some((_, q)) = p.split_once(':')
            && q != arch
            && q != "all"
            && !src.foreign_architectures.iter().any(|f| f == q)
        {
            return Err(invalid(format!("« {p} » demande l'architecture {q}, non déclarée.")));
        }
    }

    if src.method != Method::Debs && !src.debs.is_empty() {
        return Err(invalid("liste [[debs]] inattendue pour cette méthode."));
    }
    if src.method != Method::Archive && src.archive.is_some() {
        return Err(invalid("table [archive] inattendue pour cette méthode."));
    }
    match src.method {
        Method::Apt => {
            if src.packages.is_empty() {
                return Err(invalid("aucun paquet indiqué."));
            }
        }
        Method::Debs => {
            if src.debs.is_empty() || src.debs.len() > MAX_ENTRIES {
                return Err(invalid("liste de .deb vide ou trop longue."));
            }
            for d in &mut src.debs {
                check_https_url(&d.url).map_err(invalid)?;
                let what = d.url.clone();
                normalize_sha(&mut d.sha256, &what)?;
            }
        }
        Method::Archive => {
            let a = src.archive.as_mut().ok_or_else(|| invalid("table [archive] manquante."))?;
            check_https_url(&a.url).map_err(invalid)?;
            let what = a.url.clone();
            normalize_sha(&mut a.sha256, &what)?;
            if a.max_bytes == 0 || a.max_bytes > MAX_ARCHIVE_BYTES {
                return Err(invalid("archive.max_bytes hors limites."));
            }
            if a.members.is_empty() || a.members.len() > MAX_ENTRIES {
                return Err(invalid("liste des membres de l'archive vide ou trop longue."));
            }
            let mut names = BTreeSet::new();
            for m in &mut a.members {
                if !DEB_NAME_RE.is_match(&m.name) {
                    return Err(invalid(format!("nom de membre refusé : « {} ».", m.name)));
                }
                if !names.insert(m.name.clone()) {
                    return Err(invalid(format!("membre « {} » en double.", m.name)));
                }
                let what = m.name.clone();
                normalize_sha(&mut m.sha256, &what)?;
                if m.package.contains(':') {
                    return Err(invalid(format!("paquet « {} » : pas de qualificatif d'architecture.", m.package)));
                }
                check_packages(std::slice::from_ref(&m.package))?;
            }
        }
    }
    Ok(src)
}

/// Architecture Debian de la machine (`dpkg --print-architecture`).
pub fn dpkg_arch(ctx: &Ctx<'_>) -> Result<String, String> {
    let out = ctx.run(&Cmd::new(bin::DPKG, ["--print-architecture"]));
    let arch = out.stdout.trim().to_string();
    if out.success() && ARCH_RE.is_match(&arch) {
        Ok(arch)
    } else {
        Err(format!("Architecture de la machine introuvable ({}).", out.failure_fr()))
    }
}

/// Architectures étrangères déjà configurées (`dpkg --print-foreign-architectures`).
pub fn foreign_architectures(ctx: &Ctx<'_>) -> Result<Vec<String>, String> {
    let out = ctx.run(&Cmd::new(bin::DPKG, ["--print-foreign-architectures"]));
    if !out.success() {
        return Err(format!("Architectures de dpkg illisibles ({}).", out.failure_fr()));
    }
    Ok(out.stdout.lines().map(str::trim).filter(|l| ARCH_RE.is_match(l)).map(str::to_string).collect())
}

/// Un paquet de l'architecture `arch` est-il connu de dpkg (installé, configuré à moitié,
/// fichiers de configuration restants…) ? Une erreur de lecture compte comme « oui » : dans le
/// doute, l'architecture n'est pas retirée.
fn architecture_in_use(ctx: &Ctx<'_>, arch: &str) -> bool {
    let out = ctx.run(&Cmd::new(DPKG_QUERY, ["-W", "-f", "${Architecture}\t${db:Status-Status}\n"]));
    if !out.success() {
        return true;
    }
    out.stdout.lines().any(|l| {
        let mut it = l.split('\t');
        it.next() == Some(arch) && it.next().is_some_and(|s| s.trim() != "not-installed")
    })
}

/// Retire les architectures ajoutées par cette action si aucun paquet ne les utilise.
fn rollback_architectures(ctx: &Ctx<'_>, added: &[String]) -> Option<String> {
    let mut kept = Vec::new();
    for a in added {
        if architecture_in_use(ctx, a) || !ctx.run(&Cmd::new(bin::DPKG, ["--remove-architecture", a])).success() {
            kept.push(a.clone());
        }
    }
    (!kept.is_empty()).then(|| format!("l'architecture {} reste activée", kept.join(", ")))
}

/// Active les architectures étrangères manquantes ; renvoie celles qui ont été ajoutées.
fn add_architectures(ctx: &Ctx<'_>, wanted: &[String]) -> Result<Vec<String>, String> {
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let present = foreign_architectures(ctx)?;
    let mut added = Vec::new();
    for a in wanted.iter().filter(|a| !present.contains(a)) {
        let out = ctx.run(&Cmd::new(bin::DPKG, ["--add-architecture", a.as_str()]));
        if !out.success() {
            let note = rollback_architectures(ctx, &added);
            return Err(with_note(
                format!("Activation de l'architecture {a} impossible ({}).", out.failure_fr()),
                note,
            ));
        }
        added.push(a.clone());
    }
    Ok(added)
}

fn with_note(mut msg: String, note: Option<String>) -> String {
    if let Some(n) = note {
        msg.push_str(&format!(" (Remarque : {n}.)"));
    }
    msg
}

/// `apt-get update` obligatoire (nouvelle architecture : index i386 absents).
fn force_update(ctx: &Ctx<'_>) -> Result<(), String> {
    let out = ctx.run(&Cmd::new(bin::APT_GET, ["-q", "update"]).timeout(UPDATE_TIMEOUT));
    if out.success() {
        let _ = fsutil::ensure_dir(&ctx.cfg.cache_dir, 0o700)
            .and_then(|()| fsutil::write_atomic(&ctx.cfg.apt_update_stamp(), b"", 0o600));
        Ok(())
    } else {
        Err(format!("Mise à jour des index impossible : {}", apt_error_fr(&out)))
    }
}

/// `apt-get -s -q -o APT::Cmd::Pattern-Only=true install -- <cibles>` (aucun effet).
fn simulate_install(ctx: &Ctx<'_>, targets: &[String]) -> CmdOutput {
    let mut args: Vec<String> =
        ["-s", "-q", "-o", "APT::Cmd::Pattern-Only=true", "install", "--"].map(String::from).to_vec();
    args.extend(targets.iter().cloned());
    ctx.run(&Cmd::new(bin::APT_GET, args).timeout(SIMULATE_TIMEOUT))
}

/// Vérifie le plan de la simulation : aucun retrait, et chaque paquet attendu (nom exact,
/// sans architecture) est installé ou déjà à jour.
fn check_plan(sim: &CmdOutput, expected: &[String]) -> Result<(), String> {
    if !sim.success() {
        return Err(format!("Installation de Wine impossible : {}", apt_error_fr(sim)));
    }
    let plan = AptPlan::parse(&sim.stdout);
    if !plan.removals.is_empty() {
        let mut list = plan.removals.clone();
        list.truncate(15);
        return Err(format!(
            "Installation de Wine refusée : elle retirerait des paquets installés ({}).",
            list.join(", ")
        ));
    }
    let missing: Vec<&String> = expected
        .iter()
        .filter(|p| {
            let base = p.split(':').next().unwrap_or(p);
            !plan.installs.iter().chain(&plan.already).any(|n| n == base)
        })
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Installation de Wine refusée : « {} » ne désigne pas exactement un paquet installable.",
            missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" », « ")
        ));
    }
    Ok(())
}

/// Nom local sûr pour le i-ème .deb.
fn local_deb_name(index: usize, url: &str) -> String {
    let last = url.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or("");
    if DEB_NAME_RE.is_match(last) { format!("{index:02}-{last}") } else { format!("{index:02}-paquet.deb") }
}

/// Télécharge et vérifie les .deb dans `dir` ; renvoie leurs chemins absolus.
fn fetch_debs(ctx: &Ctx<'_>, debs: &[DebSource], dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::with_capacity(debs.len());
    for (i, d) in debs.iter().enumerate() {
        let dest = dir.join(local_deb_name(i + 1, &d.url));
        download::download(ctx, &d.url, &dest, &d.sha256, MAX_DEB_BYTES)?;
        files.push(dest);
    }
    Ok(files)
}

/// Télécharge l'archive, vérifie son empreinte, extrait les membres listés (vérifiés un à un)
/// puis supprime l'archive pour limiter l'espace disque occupé pendant l'installation.
fn fetch_archive(ctx: &Ctx<'_>, a: &ArchiveSource, dir: &Path) -> Result<Vec<PathBuf>, String> {
    let tar = dir.join("archive.tar");
    download::download(ctx, &a.url, &tar, &a.sha256, a.max_bytes)?;
    let debs = dir.join("debs");
    std::fs::create_dir(&debs).map_err(|e| format!("Répertoire d'extraction indisponible : {e}."))?;
    let r = wine_archive::extract_members(&tar, &a.members, &debs, MAX_DEB_BYTES);
    let _ = std::fs::remove_file(&tar);
    r
}

/// Répertoire temporaire réservé à root (0700), sur disque plutôt qu'en tmpfs (RAM).
fn download_dir(ctx: &Ctx<'_>) -> Result<tempfile::TempDir, String> {
    fsutil::ensure_dir(&ctx.cfg.cache_dir, 0o700)
        .map_err(|e| format!("Répertoire de téléchargement indisponible : {e}."))?;
    tempfile::Builder::new()
        .prefix("wine-")
        .tempdir_in(&ctx.cfg.cache_dir)
        .map_err(|e| format!("Répertoire de téléchargement indisponible : {e}."))
}

/// Cibles d'apt-get (chemins absolus de .deb vérifiés, puis paquets des dépôts), libellés
/// affichés et paquets dont la simulation doit montrer l'installation.
struct Plan {
    targets: Vec<String>,
    label: Vec<String>,
    expected: Vec<String>,
    _tmp: Option<tempfile::TempDir>,
}

fn prepare(ctx: &Ctx<'_>, src: &ArchSource) -> Result<Plan, String> {
    let files_plan = |files: Vec<PathBuf>, expected: Vec<String>, tmp| {
        let mut targets: Vec<String> = files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        targets.extend(src.packages.iter().cloned());
        let mut label: Vec<String> =
            files.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
        label.extend(src.packages.iter().cloned());
        let mut expected = expected;
        expected.extend(src.packages.iter().cloned());
        Plan { targets, label, expected, _tmp: Some(tmp) }
    };
    match src.method {
        Method::Apt => Ok(Plan {
            targets: src.packages.clone(),
            label: src.packages.clone(),
            expected: src.packages.clone(),
            _tmp: None,
        }),
        Method::Debs => {
            let tmp = download_dir(ctx)?;
            let files = fetch_debs(ctx, &src.debs, tmp.path())?;
            Ok(files_plan(files, Vec::new(), tmp))
        }
        Method::Archive => {
            let a = src.archive.as_ref().ok_or_else(|| invalid("table [archive] manquante."))?;
            let tmp = download_dir(ctx)?;
            let files = fetch_archive(ctx, a, tmp.path())?;
            Ok(files_plan(files, a.members.iter().map(|m| m.package.clone()).collect(), tmp))
        }
    }
}

/// Installe Wine pour l'architecture courante.
pub fn install(ctx: &Ctx<'_>) -> ActionResult {
    let arch = match dpkg_arch(ctx) {
        Ok(a) => a,
        Err(e) => return ActionResult::err(e),
    };
    let src = match load_source(&ctx.cfg.wine_sources, &arch) {
        Ok(s) => s,
        Err(e) => return ActionResult::err(e),
    };
    let added = match add_architectures(ctx, &src.foreign_architectures) {
        Ok(a) => a,
        Err(e) => return ActionResult::err(e),
    };
    // À partir d'ici, tout échec retire l'architecture ajoutée (si rien ne l'utilise).
    let fail = |msg: String| ActionResult::err(with_note(msg, rollback_architectures(ctx, &added)));
    let warning = if added.is_empty() {
        update_if_stale(ctx)
    } else {
        if let Err(e) = force_update(ctx) {
            return fail(e);
        }
        None
    };
    let plan = match prepare(ctx, &src) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    if let Err(e) = check_plan(&simulate_install(ctx, &plan.targets), &plan.expected) {
        return fail(with_note(e, warning));
    }
    let out = apt_install(ctx, &plan.targets, INSTALL_TIMEOUT);
    if !out.success() {
        return fail(format!("Installation de Wine impossible : {}", apt_error_fr(&out)));
    }
    let mut r = install_success(&plan.label, &out, warning);
    r.message = format!("Wine est installé ({arch}). Les programmes Windows peuvent maintenant être lancés.");
    if let Some(d) = r.data.as_mut() {
        d["arch"] = json!(arch);
        d["method"] = json!(src.method.as_str());
        d["foreign_architectures_added"] = json!(added);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::wine_archive::tests::TarBuilder;
    use super::*;
    use crate::config::Config;
    use crate::download::sha256_hex;
    use crate::testutil::FakeRunner;

    const FIXTURE: &str = include_str!("../../tests/fixtures/wine-sources.toml");
    const SHIPPED: &str = include_str!("../../../../packaging/files/usr/share/osmose/wine-sources.toml");

    fn setup(sources: &str) -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::under(dir.path());
        std::fs::create_dir_all(cfg.wine_sources.parent().unwrap()).unwrap();
        std::fs::write(&cfg.wine_sources, sources).unwrap();
        std::fs::create_dir_all(&cfg.apt_lists_dir).unwrap();
        std::fs::write(cfg.apt_lists_dir.join("x_InRelease"), "x").unwrap();
        (dir, cfg)
    }

    fn arch(runner: &FakeRunner, a: &str) {
        runner.on("/usr/bin/dpkg --print-architecture", CmdOutput::ok(format!("{a}\n")));
    }

    /// Simulation d'apt-get qui « installe » les noms donnés.
    fn sim_installs(runner: &FakeRunner, names: &[&str]) {
        let body: String = names.iter().map(|n| format!("Inst {n} (1.0 Debian:13 [amd64])\n")).collect();
        runner.on("/usr/bin/apt-get -s", CmdOutput::ok(format!("{body}0 upgraded, {} newly installed\n", names.len())));
    }

    #[test]
    fn fixture_and_shipped_sources_parse_for_both_architectures() {
        let (_d, cfg) = setup(FIXTURE);
        let amd = load_source(&cfg.wine_sources, "amd64").unwrap();
        assert_eq!(amd.method, Method::Apt);
        assert_eq!(amd.foreign_architectures, ["i386"]);
        let arm = load_source(&cfg.wine_sources, "arm64").unwrap();
        assert_eq!(arm.method, Method::Archive);
        assert_eq!(arm.archive.unwrap().members.len(), 2);
        assert!(load_source(&cfg.wine_sources, "riscv64").unwrap_err().contains("riscv64"));

        let (_d, cfg) = setup(SHIPPED);
        let amd = load_source(&cfg.wine_sources, "amd64").unwrap();
        assert_eq!(amd.foreign_architectures, ["i386"]);
        assert!(amd.packages.contains(&"wine32:i386".to_string()) && amd.packages.contains(&"bubblewrap".to_string()));
        let arm = load_source(&cfg.wine_sources, "arm64").unwrap();
        let a = arm.archive.unwrap();
        assert!(a.url.starts_with("https://github.com/AndreRH/hangover/releases/download/hangover-11.0/"));
        assert_eq!(a.sha256, "354ce13e353fc6137fd2fd8848edf1aef08e90ed8befae805d842c03dca91fa3");
        assert!(a.members.iter().any(|m| m.package == "hangover-wine"));
        assert!(arm.packages.contains(&"bubblewrap".to_string()));
    }

    #[test]
    fn apt_method_simulates_then_installs_listed_packages() {
        let (_d, cfg) = setup("[amd64]\nmethod = \"apt\"\npackages = [\"wine\", \"wine64\"]\n");
        let runner = FakeRunner::new();
        arch(&runner, "amd64");
        sim_installs(&runner, &["libwine", "wine64", "wine"]);
        let fetched = runner.serve_downloads(Default::default());
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = install(&ctx);
        assert!(r.ok, "{r:?}");
        let lines = runner.lines();
        let sim = lines.iter().position(|l| l.starts_with("/usr/bin/apt-get -s")).unwrap();
        assert_eq!(lines[sim], "/usr/bin/apt-get -s -q -o APT::Cmd::Pattern-Only=true install -- wine wine64");
        let last = lines.last().unwrap();
        assert!(last.starts_with("/usr/bin/apt-get -y -q --no-remove -o APT::Cmd::Pattern-Only=true "), "{last}");
        assert!(last.ends_with("install -- wine wine64"), "{last}");
        assert!(sim < lines.len() - 1, "simulation avant l'installation");
        assert!(!runner.ran("/usr/bin/dpkg --add-architecture"), "aucune architecture étrangère demandée");
        assert!(fetched.lock().unwrap().is_empty());
        assert_eq!(r.data.unwrap()["method"], "apt");
    }

    const MULTIARCH: &str = "[amd64]\nmethod = \"apt\"\npackages = [\"wine\", \"wine64\", \"wine32:i386\"]\nforeign_architectures = [\"i386\"]\n";

    #[test]
    fn missing_foreign_architecture_is_added_and_indexes_refreshed() {
        let (_d, cfg) = setup(MULTIARCH);
        let runner = FakeRunner::new();
        arch(&runner, "amd64");
        runner.on("/usr/bin/dpkg --print-foreign-architectures", CmdOutput::ok(""));
        sim_installs(&runner, &["wine", "wine64", "wine32:i386", "libwine:i386"]);
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = install(&ctx);
        assert!(r.ok, "{r:?}");
        let lines = runner.lines();
        let pos = |p: &str| lines.iter().position(|l| l.starts_with(p)).unwrap_or_else(|| panic!("{p} : {lines:?}"));
        // Index récents (fixture), mais l'ajout d'une architecture force `apt-get update`.
        assert!(pos("/usr/bin/dpkg --add-architecture i386") < pos("/usr/bin/apt-get -q update"));
        assert!(pos("/usr/bin/apt-get -q update") < pos("/usr/bin/apt-get -s"));
        assert!(lines.last().unwrap().ends_with("install -- wine wine64 wine32:i386"));
        assert!(!runner.ran("/usr/bin/dpkg --remove-architecture"));
        assert_eq!(r.data.unwrap()["foreign_architectures_added"], json!(["i386"]));
    }

    #[test]
    fn present_foreign_architecture_is_not_added_again() {
        let (_d, cfg) = setup(MULTIARCH);
        let runner = FakeRunner::new();
        arch(&runner, "amd64");
        runner.on("/usr/bin/dpkg --print-foreign-architectures", CmdOutput::ok("i386\n"));
        sim_installs(&runner, &["wine", "wine64", "wine32"]);
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(install(&ctx).ok);
        assert!(!runner.ran("/usr/bin/dpkg --add-architecture"));
        assert!(!runner.ran("/usr/bin/apt-get -q update"), "index récents : pas de mise à jour forcée");
        // Échec de l'installation : l'architecture préexistante n'est jamais retirée.
        let runner = FakeRunner::new();
        arch(&runner, "amd64");
        runner.on("/usr/bin/dpkg --print-foreign-architectures", CmdOutput::ok("i386\n"));
        runner.on("/usr/bin/apt-get -s", CmdOutput::fail(100, "E: Unable to locate package wine32:i386\n"));
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(!install(&ctx).ok);
        assert!(!runner.ran("/usr/bin/dpkg --remove-architecture"));
    }

    #[test]
    fn failed_install_removes_the_added_architecture_only_if_unused() {
        for (in_use, removed) in [(false, true), (true, false)] {
            let (_d, cfg) = setup(MULTIARCH);
            let runner = FakeRunner::new();
            arch(&runner, "amd64");
            runner.on("/usr/bin/dpkg --print-foreign-architectures", CmdOutput::ok(""));
            sim_installs(&runner, &["wine", "wine64", "wine32"]);
            runner.on(
                "/usr/bin/apt-get -y",
                CmdOutput::fail(100, "E: Sub-process /usr/bin/dpkg returned an error code (1)\n"),
            );
            let query = if in_use {
                "amd64\tinstalled\ni386\thalf-installed\n"
            } else {
                "amd64\tinstalled\nall\tinstalled\ni386\tnot-installed\n"
            };
            runner.on("/usr/bin/dpkg-query -W", CmdOutput::ok(query));
            let ctx = Ctx { runner: &runner, cfg: &cfg };
            let r = install(&ctx);
            assert!(!r.ok);
            assert_eq!(runner.ran("/usr/bin/dpkg --remove-architecture i386"), removed, "{:?}", runner.lines());
            assert_eq!(r.message.contains("reste activée"), !removed, "{}", r.message);
        }
        // Échec de `apt-get update` après l'ajout : retrait aussi.
        let (_d, cfg) = setup(MULTIARCH);
        let runner = FakeRunner::new();
        arch(&runner, "amd64");
        runner.on("/usr/bin/dpkg --print-foreign-architectures", CmdOutput::ok(""));
        runner.on("/usr/bin/apt-get -q update", CmdOutput::fail(100, "E: Failed to fetch https://deb.debian.org/x\n"));
        runner.on("/usr/bin/dpkg-query -W", CmdOutput::ok("amd64\tinstalled\n"));
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = install(&ctx);
        assert!(!r.ok && r.message.contains("index"), "{}", r.message);
        assert!(runner.ran("/usr/bin/dpkg --remove-architecture i386"));
        assert!(!runner.ran("/usr/bin/apt-get -s"));
        // dpkg-query illisible : dans le doute, rien n'est retiré.
        let runner = FakeRunner::new();
        arch(&runner, "amd64");
        runner.on("/usr/bin/dpkg --print-foreign-architectures", CmdOutput::ok(""));
        runner.on("/usr/bin/apt-get -s", CmdOutput::fail(100, "E: x\n"));
        runner.on("/usr/bin/dpkg-query -W", CmdOutput::fail(2, "dpkg-query: error\n"));
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(!install(&ctx).ok);
        assert!(!runner.ran("/usr/bin/dpkg --remove-architecture"));
    }

    #[test]
    fn simulation_refuses_removals_and_inexact_names() {
        let (_d, cfg) = setup(MULTIARCH);
        let runner = FakeRunner::new();
        arch(&runner, "amd64");
        runner.on("/usr/bin/dpkg --print-foreign-architectures", CmdOutput::ok("i386\n"));
        runner.on(
            "/usr/bin/apt-get -s",
            CmdOutput::ok("Remv osmose-base [1.0]\nInst wine (1)\nInst wine64 (1)\nInst wine32:i386 (1)\n"),
        );
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = install(&ctx);
        assert!(!r.ok && r.message.contains("retirerait") && r.message.contains("osmose-base"), "{}", r.message);
        assert!(!runner.ran("/usr/bin/apt-get -y"), "rien n'est installé");
        // Paquet virtuel remplacé par un fournisseur : refus.
        let runner = FakeRunner::new();
        arch(&runner, "amd64");
        runner.on("/usr/bin/dpkg --print-foreign-architectures", CmdOutput::ok("i386\n"));
        sim_installs(&runner, &["wine", "wine64", "wine32-provider"]);
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = install(&ctx);
        assert!(!r.ok && r.message.contains("wine32:i386"), "{}", r.message);
        assert!(!runner.ran("/usr/bin/apt-get -y"));
    }

    fn archive_sources(tar_sha: &str, members: &[(&str, &[u8], &str)]) -> String {
        let mut s = format!(
            "[arm64]\nmethod = \"archive\"\npackages = [\"bubblewrap\"]\n[arm64.archive]\nurl = \"https://github.com/AndreRH/hangover/releases/download/hangover-11.0/h.tar\"\nsha256 = \"{tar_sha}\"\nmax_bytes = 1048576\n"
        );
        for (name, data, pkg) in members {
            s.push_str(&format!(
                "[[arm64.archive.members]]\nname = \"{name}\"\nsha256 = \"{}\"\npackage = \"{pkg}\"\n",
                sha256_hex(data)
            ));
        }
        s
    }

    #[test]
    fn archive_method_downloads_verifies_extracts_and_installs_local_debs() {
        let wine = b"deb hangover-wine".repeat(100);
        let fex = b"deb fex".to_vec();
        let tar = TarBuilder::default()
            .file("hangover-wine_11.0~trixie_arm64.deb", &wine)
            .file("dxvk-v2.7.1.tar.gz", b"ignored")
            .file("hangover-libarm64ecfex_11.0_arm64.deb", &fex)
            .finish();
        let sources = archive_sources(
            &sha256_hex(&tar),
            &[
                ("hangover-libarm64ecfex_11.0_arm64.deb", &fex, "hangover-libarm64ecfex"),
                ("hangover-wine_11.0~trixie_arm64.deb", &wine, "hangover-wine"),
            ],
        );
        let (_d, cfg) = setup(&sources);
        let runner = FakeRunner::new();
        arch(&runner, "arm64");
        let url = "https://github.com/AndreRH/hangover/releases/download/hangover-11.0/h.tar";
        let fetched = runner.serve_downloads([(url.to_string(), tar.clone())].into());
        let seen: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Default::default();
        let seen2 = std::sync::Arc::clone(&seen);
        runner.hook(move |cmd| {
            if cmd.program != bin::APT_GET || cmd.args[0] != "-s" {
                return None;
            }
            // Les .deb extraits existent au moment de la simulation, avec le bon contenu.
            for a in cmd.args.iter().filter(|a| a.ends_with(".deb")) {
                seen2.lock().unwrap().push(std::fs::read(a).unwrap());
            }
            Some(CmdOutput::ok(
                "Inst hangover-libarm64ecfex (11.0 local-deb [arm64])\nInst hangover-wine (11.0~trixie local-deb [arm64])\nInst bubblewrap (0.12)\n",
            ))
        });
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = install(&ctx);
        assert!(r.ok, "{r:?}");
        assert_eq!(*fetched.lock().unwrap(), [url]);
        assert_eq!(*seen.lock().unwrap(), vec![fex.clone(), wine.clone()]);
        let calls = runner.calls.lock().unwrap().clone();
        let dl = calls.iter().find(|c| c.program == "/usr/bin/prlimit").unwrap();
        assert_eq!(dl.args[0], "--fsize=1048576", "plafond de l'archive");
        let inst = calls.last().unwrap();
        assert!(inst.args.contains(&"--no-remove".to_string()));
        let sep = inst.args.iter().position(|x| x == "--").unwrap();
        let targets = &inst.args[sep + 1..];
        assert_eq!(targets.len(), 3);
        assert!(targets[0].starts_with(cfg.cache_dir.to_str().unwrap()));
        assert!(targets[0].ends_with("/debs/hangover-libarm64ecfex_11.0_arm64.deb"));
        assert!(targets[1].ends_with("/debs/hangover-wine_11.0~trixie_arm64.deb"));
        assert_eq!(targets[2], "bubblewrap");
        // Tout est supprimé après l'installation.
        let left: Vec<_> = std::fs::read_dir(&cfg.cache_dir).unwrap().flatten().filter(|e| e.path().is_dir()).collect();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(r.data.unwrap()["method"], "archive");
    }

    #[test]
    fn archive_problems_abort_before_apt() {
        let data = b"deb".to_vec();
        let url = "https://github.com/AndreRH/hangover/releases/download/hangover-11.0/h.tar";
        // Archive falsifiée (empreinte globale), membre falsifié, simulation qui ne montre pas
        // le paquet attendu.
        let good = TarBuilder::default().file("a.deb", &data).finish();
        let tampered_member = TarBuilder::default().file("a.deb", b"autre").finish();
        let cases: Vec<(String, Vec<u8>, &str)> = vec![
            (archive_sources(&"0".repeat(64), &[("a.deb", &data, "a")]), good.clone(), "SHA-256 incorrecte"),
            (
                archive_sources(&sha256_hex(&tampered_member), &[("a.deb", &data, "a")]),
                tampered_member,
                "SHA-256 incorrecte pour « a.deb »",
            ),
            (archive_sources(&sha256_hex(&good), &[("a.deb", &data, "autre-paquet")]), good, "autre-paquet"),
        ];
        for (sources, tar, needle) in cases {
            let (_d, cfg) = setup(&sources);
            let runner = FakeRunner::new();
            arch(&runner, "arm64");
            runner.serve_downloads([(url.to_string(), tar)].into());
            runner.on("/usr/bin/apt-get -s", CmdOutput::ok("Inst a (1 local-deb [arm64])\nInst bubblewrap (1)\n"));
            let ctx = Ctx { runner: &runner, cfg: &cfg };
            let r = install(&ctx);
            assert!(!r.ok && r.message.contains(needle), "{needle} : {}", r.message);
            assert!(!runner.ran("/usr/bin/apt-get -y"));
            let left: Vec<_> =
                std::fs::read_dir(&cfg.cache_dir).unwrap().flatten().filter(|e| e.path().is_dir()).collect();
            assert!(left.is_empty(), "{left:?}");
        }
    }

    #[test]
    fn debs_method_downloads_verifies_and_installs_local_files() {
        let a = b"deb-one".to_vec();
        let b = b"deb-two".to_vec();
        let sources = format!(
            "[arm64]\nmethod = \"debs\"\npackages = [\"libgl1\"]\n[[arm64.debs]]\nurl = \"https://dl.example.org/pool/hangover-wine_10.0_arm64.deb\"\nsha256 = \"{}\"\n[[arm64.debs]]\nurl = \"https://dl.example.org/get?id=2\"\nsha256 = \"{}\"\n",
            sha256_hex(&a),
            sha256_hex(&b).to_uppercase()
        );
        let (_d, cfg) = setup(&sources);
        let runner = FakeRunner::new();
        arch(&runner, "arm64");
        sim_installs(&runner, &["hangover-wine", "libgl1"]);
        let fetched = runner.serve_downloads(
            [
                ("https://dl.example.org/pool/hangover-wine_10.0_arm64.deb".to_string(), a.clone()),
                ("https://dl.example.org/get?id=2".to_string(), b),
            ]
            .into(),
        );
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = install(&ctx);
        assert!(r.ok, "{r:?}");
        assert_eq!(fetched.lock().unwrap().len(), 2);
        let calls = runner.calls.lock().unwrap().clone();
        let dl = calls.iter().find(|c| c.program == "/usr/bin/prlimit").unwrap();
        assert_eq!(dl.args[0], format!("--fsize={MAX_DEB_BYTES}"));
        assert_eq!(dl.args.last().unwrap(), &format!("SHA256:{}", sha256_hex(&a)));
        assert!(runner.ran("/usr/bin/apt-get -s"), "simulation aussi pour les .deb");
        let inst = calls.last().unwrap();
        assert!(inst.args.contains(&"--no-remove".to_string()));
        let sep = inst.args.iter().position(|x| x == "--").unwrap();
        let targets = &inst.args[sep + 1..];
        assert_eq!(targets.len(), 3);
        assert!(targets[0].ends_with("/01-hangover-wine_10.0_arm64.deb"));
        assert!(targets[1].ends_with("/02-paquet.deb"));
        assert_eq!(targets[2], "libgl1");
        assert!(!Path::new(&targets[0]).exists());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&cfg.cache_dir).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn checksum_mismatch_aborts_before_apt() {
        let sources = format!(
            "[arm64]\nmethod = \"debs\"\n[[arm64.debs]]\nurl = \"https://dl.example.org/a.deb\"\nsha256 = \"{}\"\n",
            "0".repeat(64)
        );
        let (_d, cfg) = setup(&sources);
        let runner = FakeRunner::new();
        arch(&runner, "arm64");
        runner.serve_downloads([("https://dl.example.org/a.deb".to_string(), b"tampered".to_vec())].into());
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = install(&ctx);
        assert!(!r.ok);
        assert!(r.message.contains("SHA-256 incorrecte"), "{}", r.message);
        assert!(!runner.ran("/usr/bin/apt-get -y"));
        let left: Vec<_> = std::fs::read_dir(&cfg.cache_dir).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn invalid_sources_are_rejected() {
        let sha = "a".repeat(64);
        let member = |name: &str, pkg: &str| {
            format!(
                "[arm64]\nmethod = \"archive\"\n[arm64.archive]\nurl = \"https://x.org/a.tar\"\nsha256 = \"{sha}\"\nmax_bytes = 100\n[[arm64.archive.members]]\nname = \"{name}\"\nsha256 = \"{sha}\"\npackage = \"{pkg}\"\n"
            )
        };
        for (arch, bad) in [
            (
                "arm64",
                format!("[arm64]\nmethod = \"debs\"\n[[arm64.debs]]\nurl = \"http://x/a.deb\"\nsha256 = \"{sha}\"\n"),
            ),
            (
                "arm64",
                "[arm64]\nmethod = \"debs\"\n[[arm64.debs]]\nurl = \"https://x/a.deb\"\nsha256 = \"abc\"\n".into(),
            ),
            ("arm64", "[arm64]\nmethod = \"apt\"\npackages = [\"wine; reboot\"]\n".into()),
            ("arm64", "[arm64]\nmethod = \"apt\"\npackages = []\n".into()),
            ("arm64", "[arm64]\nmethod = \"curl\"\n".into()),
            ("arm64", "[arm64]\nmethod = \"apt\"\npackages = [\"wine\"]\nfrobnicate = true\n".into()),
            // Architectures étrangères.
            ("amd64", "[amd64]\nmethod = \"apt\"\npackages = [\"wine\"]\nforeign_architectures = [\"armhf\"]\n".into()),
            (
                "amd64",
                "[amd64]\nmethod = \"apt\"\npackages = [\"wine\"]\nforeign_architectures = [\"i386\", \"i386\"]\n"
                    .into(),
            ),
            ("amd64", "[amd64]\nmethod = \"apt\"\npackages = [\"wine\"]\nforeign_architectures = [\"-o\"]\n".into()),
            ("arm64", "[arm64]\nmethod = \"apt\"\npackages = [\"wine\"]\nforeign_architectures = [\"i386\"]\n".into()),
            ("amd64", "[amd64]\nmethod = \"apt\"\npackages = [\"wine32:i386\"]\n".into()),
            // Archive.
            ("arm64", "[arm64]\nmethod = \"archive\"\n".into()),
            ("arm64", member("../x.deb", "x")),
            ("arm64", member("sub/x.deb", "x")),
            ("arm64", member("x.tar.gz", "x")),
            ("arm64", member("x.deb", "x;y")),
            ("arm64", member("x.deb", "x:amd64")),
            ("arm64", member("x.deb", "")),
            ("arm64", member("x.deb", "x").replace("max_bytes = 100", "max_bytes = 0")),
            ("arm64", member("x.deb", "x").replace("max_bytes = 100", "max_bytes = 99999999999")),
            ("arm64", member("x.deb", "x").replace("https://x.org/a.tar", "http://x.org/a.tar")),
            (
                "arm64",
                member("x.deb", "x")
                    + &format!("[[arm64.archive.members]]\nname = \"x.deb\"\nsha256 = \"{sha}\"\npackage = \"y\"\n"),
            ),
            ("arm64", member("x.deb", "x").replace("method = \"archive\"", "method = \"apt\"\npackages = [\"a\"]")),
        ] {
            let (_d, cfg) = setup(&bad);
            assert!(load_source(&cfg.wine_sources, arch).is_err(), "{bad}");
        }
        let (_d, cfg) = setup(&member("x.deb", "x"));
        assert!(load_source(&cfg.wine_sources, "arm64").is_ok());
    }
}
