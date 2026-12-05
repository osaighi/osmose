//! Paquets Debian : `apt-get install` / `apt-get remove` (jamais `purge`).
//!
//! Un nom confirmé par l'utilisateur doit désigner **exactement** les paquets touchés.
//! Or `apt-get` interprète certains noms :
//! - suffixe `-` / `+` (« modificateurs ») : `install -- openssh-server-` **retire**
//!   openssh-server, `remove -- cowsay+` **installe** cowsay, sauf si un paquet porte
//!   exactement ce nom (`g++`) ;
//! - un nom contenant `.` sans paquet de ce nom exact devient une expression régulière
//!   cherchée en sous-chaîne (`remove -- fonts-.` retire des dizaines de paquets) ;
//! - un paquet virtuel est remplacé silencieusement par son fournisseur.
//!
//! Défenses (vérifiées avec apt 3.0.4 de trixie) :
//! - `-o APT::Cmd::Pattern-Only=true` partout : plus de repli implicite vers une expression
//!   régulière ou un motif (seuls `^…`/`…$`/`?…`/`~…` le seraient, refusés par le contrat) ;
//! - simulation (`apt-get -s`) avant toute exécution, et comparaison avec la demande :
//!   * installation : aucun retrait, et chaque nom demandé apparaît tel quel (`Inst <nom>`
//!     ou « déjà la version la plus récente ») ;
//!   * désinstallation : aucune installation, aucun paquet protégé, aucun paquet retiré qui
//!     n'ait pas été nommé, et chaque nom demandé est retiré ou « non installé » ;
//! - `--no-remove` à l'installation réelle : apt s'arrête au lieu de retirer quoi que ce soit.

use std::collections::BTreeSet;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use osmose_proto::broker::{ActionResult, PROTECTED_PACKAGES};
use regex::Regex;
use serde_json::json;

use super::Ctx;
use crate::config::Config;
use crate::runner::{Cmd, CmdOutput, bin};

/// Âge maximal des index apt avant un `apt-get update`.
pub const LISTS_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const REMOVE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const SIMULATE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

static SUMMARY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d+) upgraded, (\d+) newly installed, (\d+) to remove and (\d+) not upgraded").unwrap()
});
static NEWEST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^([a-z0-9][a-z0-9+.\-]*(?::[a-z0-9]+)?) is already the newest version").unwrap());
static NOT_INSTALLED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^Package '([a-z0-9][a-z0-9+.\-:]*)' is not installed, so not removed").unwrap());
static REMV_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^Remv ([a-z0-9][a-z0-9+.\-]*)(?::[a-z0-9]+)?[ \n]").unwrap());
static INST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^Inst ([a-z0-9][a-z0-9+.\-]*)(?::[a-z0-9]+)?[ \n]").unwrap());
static LOCATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Unable to locate package ([a-z0-9][a-z0-9+.\-:]*)").unwrap());
static NO_CANDIDATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Package '?([a-z0-9][a-z0-9+.\-:]*)'? has no installation candidate").unwrap());

/// Options communes à tous les appels `apt-get install|remove` : un argument est un nom
/// exact, jamais une expression régulière ou un motif implicite.
const APT_EXACT_NAMES: [&str; 2] = ["-o", "APT::Cmd::Pattern-Only=true"];

/// Nom sans qualificatif d'architecture (`wine32:i386` → `wine32`).
fn base_name(name: &str) -> &str {
    name.split(':').next().unwrap_or(name)
}

/// Liste française courte : au plus `max` noms, puis « et N autres ».
fn short_list(names: &[String], max: usize) -> String {
    if names.len() <= max {
        return names.join(", ");
    }
    let rest = names.len() - max;
    format!("{} et {rest} autre{}", names[..max].join(", "), if rest > 1 { "s" } else { "" })
}

/// Plan d'apt-get lu dans une simulation (`apt-get -s`) : noms sans architecture.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct AptPlan {
    /// Lignes `Inst <nom>` (installations et mises à jour).
    pub installs: Vec<String>,
    /// Lignes `Remv <nom>`.
    pub removals: Vec<String>,
    /// « <nom> is already the newest version ».
    pub already: Vec<String>,
    /// « Package '<nom>' is not installed, so not removed ».
    pub not_installed: Vec<String>,
}

impl AptPlan {
    pub fn parse(sim_stdout: &str) -> Self {
        let text = format!("{sim_stdout}\n");
        let collect = |re: &Regex| -> Vec<String> {
            let mut seen = BTreeSet::new();
            re.captures_iter(&text).map(|c| base_name(&c[1]).to_string()).filter(|n| seen.insert(n.clone())).collect()
        };
        Self {
            installs: collect(&INST_RE),
            removals: collect(&REMV_RE),
            already: collect(&NEWEST_RE),
            not_installed: collect(&NOT_INSTALLED_RE),
        }
    }
}

/// `apt-get -s -q -o APT::Cmd::Pattern-Only=true <verbe> -- <noms>` (aucun effet).
fn simulate(ctx: &Ctx<'_>, verb: &str, packages: &[String]) -> CmdOutput {
    let mut args: Vec<String> = ["-s", "-q"].map(String::from).to_vec();
    args.extend(APT_EXACT_NAMES.map(String::from));
    args.push(verb.to_string());
    args.push("--".to_string());
    args.extend(packages.iter().cloned());
    ctx.run(&Cmd::new(bin::APT_GET, args).timeout(SIMULATE_TIMEOUT))
}

/// Résumé `apt-get` : (mis à jour, nouvellement installés, retirés, non mis à jour).
pub fn parse_summary(stdout: &str) -> Option<(u32, u32, u32, u32)> {
    let c = SUMMARY_RE.captures(stdout)?;
    let n = |i: usize| c[i].parse::<u32>().unwrap_or(0);
    Some((n(1), n(2), n(3), n(4)))
}

/// `t` date-t-il de moins de [`LISTS_MAX_AGE`] ? (une date future compte comme récente)
fn is_recent(t: SystemTime) -> bool {
    SystemTime::now().duration_since(t).map(|age| age <= LISTS_MAX_AGE).unwrap_or(true)
}

fn mtime(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// Les index apt sont-ils absents ou plus vieux que [`LISTS_MAX_AGE`] ?
///
/// La date des fichiers de `/var/lib/apt/lists` ne suffit pas : apt leur donne la date
/// `Last-Modified` du serveur (l'`InRelease` d'une version stable peut avoir des semaines)
/// et n'y touche pas quand le serveur répond « non modifié ». Les index sont donc récents
/// si l'un de ces repères a moins de 24 h : l'horodatage du broker (écrit après chaque
/// `apt-get update` réussi), celui d'apt (`periodic/update-success-stamp`, s'il existe),
/// ou un fichier d'index (sa date `Last-Modified` est forcément antérieure à son téléchargement).
pub fn lists_are_stale(cfg: &Config) -> bool {
    let Ok(entries) = std::fs::read_dir(&cfg.apt_lists_dir) else {
        return true;
    };
    let newest_list = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name() != "lock")
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .filter_map(|m| m.modified().ok())
        .max();
    let Some(newest_list) = newest_list else {
        return true;
    };
    ![Some(newest_list), mtime(&cfg.apt_update_stamp()), mtime(&cfg.apt_periodic_stamp())]
        .into_iter()
        .flatten()
        .any(is_recent)
}

/// `apt-get update` si nécessaire. Renvoie un avertissement (français) en cas d'échec.
pub fn update_if_stale(ctx: &Ctx<'_>) -> Option<String> {
    if !lists_are_stale(ctx.cfg) {
        return None;
    }
    let out = ctx.run(&Cmd::new(bin::APT_GET, ["-q", "update"]).timeout(UPDATE_TIMEOUT));
    if out.success() {
        // Au pire (échec d'écriture), la prochaine action refera un `apt-get update`.
        let _ = crate::fsutil::ensure_dir(&ctx.cfg.cache_dir, 0o700)
            .and_then(|()| crate::fsutil::write_atomic(&ctx.cfg.apt_update_stamp(), b"", 0o600));
        None
    } else {
        Some(format!("mise à jour des index impossible ({})", out.failure_fr()))
    }
}

/// Traduit une erreur d'apt-get en message français.
pub fn apt_error_fr(out: &CmdOutput) -> String {
    if out.timed_out {
        return "L'opération a dépassé le délai autorisé et a été interrompue.".into();
    }
    let all = format!("{}\n{}", out.stderr, out.stdout);
    if let Some(c) = LOCATE_RE.captures(&all) {
        return format!("Paquet introuvable : « {} ». Vérifiez le nom exact avec une recherche de paquets.", &c[1]);
    }
    if let Some(c) = NO_CANDIDATE_RE.captures(&all) {
        return format!("Le paquet « {} » n'a aucune version installable.", &c[1]);
    }
    if all.contains("Could not get lock")
        || all.contains("Unable to acquire the dpkg frontend lock")
        || all.contains("Unable to lock")
    {
        return "Le gestionnaire de paquets est occupé (mise à jour automatique en cours ?). Réessayez dans quelques minutes."
            .into();
    }
    if all.contains("Packages need to be removed but remove is disabled") {
        return "Installation refusée : elle retirerait des paquets déjà installés.".into();
    }
    if all.contains("No space left on device") || all.contains("You don't have enough free space") {
        return "Espace disque insuffisant.".into();
    }
    if all.contains("Unmet dependencies") || all.contains("held broken packages") {
        return format!("Dépendances impossibles à satisfaire ({}).", out.error_line());
    }
    if all.contains("Temporary failure resolving")
        || all.contains("Could not resolve")
        || all.contains("Failed to fetch")
    {
        return format!("Téléchargement impossible, vérifiez la connexion réseau ({}).", out.error_line());
    }
    format!("Échec d'apt-get ({}).", out.failure_fr())
}

fn install_args(targets: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["-y", "-q", "--no-remove"].map(String::from).to_vec();
    args.extend(APT_EXACT_NAMES.map(String::from));
    args.extend(
        ["-o", "Dpkg::Options::=--force-confdef", "-o", "Dpkg::Options::=--force-confold", "install", "--"]
            .map(String::from),
    );
    args.extend(targets.iter().cloned());
    args
}

/// `apt-get install --no-remove -- <cibles>` (noms exacts ou chemins absolus de .deb vérifiés) :
/// apt s'arrête au lieu de retirer un paquet. Répare une fois un `dpkg` interrompu
/// (`dpkg --configure -a`) puis réessaie.
pub fn apt_install(ctx: &Ctx<'_>, targets: &[String], timeout: Duration) -> CmdOutput {
    let cmd = Cmd::new(bin::APT_GET, install_args(targets)).timeout(timeout);
    let out = ctx.run(&cmd);
    if !out.success() && format!("{}{}", out.stderr, out.stdout).contains("dpkg was interrupted") {
        let fix = ctx.run(&Cmd::new(bin::DPKG, ["--configure", "-a"]).timeout(timeout));
        if fix.success() {
            return ctx.run(&cmd);
        }
    }
    out
}

/// Message de succès d'une installation.
pub fn install_success(packages: &[String], out: &CmdOutput, warning: Option<String>) -> ActionResult {
    let (upgraded, newly, _, _) = parse_summary(&out.stdout).unwrap_or_default();
    let already: Vec<String> = NEWEST_RE.captures_iter(&out.stdout).map(|c| c[1].to_string()).collect();
    let mut message = if newly > 0 {
        format!(
            "Installation terminée : {} ({newly} paquet{} installé{} au total, dépendances comprises).",
            packages.join(", "),
            if newly > 1 { "s" } else { "" },
            if newly > 1 { "s" } else { "" }
        )
    } else if upgraded > 0 {
        format!("Mise à jour effectuée : {}.", packages.join(", "))
    } else {
        format!("Déjà installé : {}.", packages.join(", "))
    };
    if let Some(w) = warning {
        message.push_str(&format!(" (Remarque : {w}.)"));
    }
    let mut r = ActionResult::ok(message);
    r.data = Some(json!({
        "requested": packages,
        "newly_installed": newly,
        "upgraded": upgraded,
        "already_installed": already,
    }));
    r
}

/// Installe des paquets (déjà validés). Simule d'abord : refus si apt retirerait quoi que ce
/// soit ou si un nom demandé ne désigne pas exactement un paquet.
pub fn install(ctx: &Ctx<'_>, packages: &[String]) -> ActionResult {
    let warning = update_if_stale(ctx);
    let fail = |mut msg: String| {
        if let Some(w) = &warning {
            msg.push_str(&format!(" (Remarque : {w}.)"));
        }
        ActionResult::err(msg)
    };
    let sim = simulate(ctx, "install", packages);
    if !sim.success() {
        return fail(apt_error_fr(&sim));
    }
    let plan = AptPlan::parse(&sim.stdout);
    if !plan.removals.is_empty() {
        return fail(format!(
            "Installation refusée : elle retirerait des paquets installés ({}). Une désinstallation doit être demandée explicitement.",
            short_list(&plan.removals, 15)
        ));
    }
    let inexact: Vec<String> = packages
        .iter()
        .filter(|p| {
            let b = base_name(p);
            !plan.installs.iter().chain(&plan.already).any(|n| n == b)
        })
        .cloned()
        .collect();
    if !inexact.is_empty() {
        return fail(format!(
            "Installation refusée : « {} » ne désigne pas exactement un paquet installable (nom approché, paquet virtuel ou suffixe « + »/« - »). Utilisez le nom exact donné par la recherche de paquets.",
            inexact.join(" », « ")
        ));
    }
    let out = apt_install(ctx, packages, INSTALL_TIMEOUT);
    if out.success() { install_success(packages, &out, warning) } else { fail(apt_error_fr(&out)) }
}

/// Un paquet que le broker ne laisse jamais retirer, même par dépendance.
pub fn is_protected(name: &str) -> bool {
    let base = name.split(':').next().unwrap_or(name);
    PROTECTED_PACKAGES.contains(&base)
        || base == "osmose"
        || base.starts_with("osmose-")
        || base.starts_with("linux-image-")
        || base.starts_with("grub-")
        || base.starts_with("shim-")
}

/// Paquets que `apt-get -s remove` retirerait.
pub fn parse_removals(sim_stdout: &str) -> Vec<String> {
    AptPlan::parse(sim_stdout).removals
}

/// Désinstalle des paquets (déjà validés). Simule d'abord et refuse tout ce que l'utilisateur
/// n'a pas confirmé nommément : installation, retrait d'un paquet non nommé (dépendances
/// inverses, expression régulière), composant essentiel, nom inexact.
pub fn remove(ctx: &Ctx<'_>, packages: &[String]) -> ActionResult {
    let sim = simulate(ctx, "remove", packages);
    if !sim.success() {
        return ActionResult::err(apt_error_fr(&sim));
    }
    let plan = AptPlan::parse(&sim.stdout);
    if !plan.installs.is_empty() {
        return ActionResult::err(format!(
            "Désinstallation refusée : elle installerait des paquets ({}).",
            short_list(&plan.installs, 15)
        ));
    }
    let blocked: Vec<String> = plan.removals.iter().filter(|p| is_protected(p)).cloned().collect();
    if !blocked.is_empty() {
        return ActionResult::err(format!(
            "Désinstallation refusée : elle retirerait aussi des composants essentiels ({}).",
            short_list(&blocked, 15)
        ));
    }
    let requested: BTreeSet<&str> = packages.iter().map(|p| base_name(p)).collect();
    let extra: Vec<String> = plan.removals.iter().filter(|p| !requested.contains(p.as_str())).cloned().collect();
    if !extra.is_empty() {
        return ActionResult::err(format!(
            "Désinstallation refusée : elle retirerait aussi des paquets non demandés ({}). Pour les retirer, nommez-les explicitement dans la demande.",
            short_list(&extra, 15)
        ));
    }
    let inexact: Vec<String> = packages
        .iter()
        .filter(|p| {
            let b = base_name(p);
            !plan.removals.iter().chain(&plan.not_installed).any(|n| n == b)
        })
        .cloned()
        .collect();
    if !inexact.is_empty() {
        return ActionResult::err(format!(
            "Désinstallation refusée : « {} » ne désigne pas exactement un paquet installé.",
            inexact.join(" », « ")
        ));
    }
    let removals = plan.removals;
    if removals.is_empty() {
        let mut r = ActionResult::ok(format!("Rien à désinstaller : {} n'est pas installé.", packages.join(", ")));
        r.data = Some(json!({"removed": [], "not_installed": plan.not_installed}));
        return r;
    }
    let mut args: Vec<String> = ["-y", "-q"].map(String::from).to_vec();
    args.extend(APT_EXACT_NAMES.map(String::from));
    args.push("remove".into());
    args.push("--".into());
    args.extend(packages.iter().cloned());
    let out = ctx.run(&Cmd::new(bin::APT_GET, args).timeout(REMOVE_TIMEOUT));
    if !out.success() {
        return ActionResult::err(apt_error_fr(&out));
    }
    let n = removals.len();
    let mut r = ActionResult::ok(format!(
        "Désinstallation terminée : {n} paquet{} retiré{} ({}).",
        if n > 1 { "s" } else { "" },
        if n > 1 { "s" } else { "" },
        removals.join(", ")
    ));
    r.data = Some(json!({"removed": removals, "not_installed": plan.not_installed}));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::FakeRunner;

    fn ctx_parts() -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::under(dir.path());
        (dir, cfg)
    }

    fn fresh_lists(cfg: &Config) {
        std::fs::create_dir_all(&cfg.apt_lists_dir).unwrap();
        std::fs::write(cfg.apt_lists_dir.join("deb.debian.org_debian_dists_trixie_InRelease"), "x").unwrap();
    }

    fn ctx<'a>(runner: &'a FakeRunner, cfg: &'a Config) -> Ctx<'a> {
        Ctx { runner, cfg }
    }

    const SIM: &str = "/usr/bin/apt-get -s -q -o APT::Cmd::Pattern-Only=true";
    const REAL_INSTALL: &str = "/usr/bin/apt-get -y -q --no-remove -o APT::Cmd::Pattern-Only=true -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold install --";

    const INSTALL_OUT: &str = "Reading package lists...\nThe following NEW packages will be installed:\n  gimp libgimp\n0 upgraded, 2 newly installed, 0 to remove and 3 not upgraded.\n";
    const GIMP_SIM: &str = "0 upgraded, 2 newly installed, 0 to remove and 3 not upgraded.\nInst libgimp (2.10 Debian:13.8/stable [amd64])\nInst gimp (2.10 Debian:13.8/stable [amd64])\nConf libgimp (2.10 Debian:13.8/stable [amd64])\nConf gimp (2.10 Debian:13.8/stable [amd64])\n";

    // Sorties réelles d'apt 3.0.4 (Debian 13), non interactif, `-s -q`.
    /// `apt-get -s -q install -- apt-` : le suffixe « - » retire le paquet.
    const APT30_INSTALL_HYPHEN: &str = "Reading package lists...\nBuilding dependency tree...\nReading state information...\nThe following packages will be REMOVED:\n  apt\nWARNING: The following essential packages will be removed.\nThis should NOT be done unless you know exactly what you are doing!\n  apt\n0 upgraded, 0 newly installed, 1 to remove and 0 not upgraded.\nRemv apt [3.0.4]\n";
    /// `apt-get -s -q install -- nano+` : le suffixe « + » est retiré, nano est installé.
    const APT30_INSTALL_PLUS: &str = "Reading package lists...\nBuilding dependency tree...\nReading state information...\nThe following additional packages will be installed:\n  libgpm2 libncursesw6\nSuggested packages:\n  gpm hunspell\nThe following NEW packages will be installed:\n  libgpm2 libncursesw6 nano\n0 upgraded, 3 newly installed, 0 to remove and 0 not upgraded.\nInst libncursesw6 (6.5+20250216-2 Debian:13.8/stable [amd64])\nInst nano (8.4-1+deb13u1 Debian:13.8/stable [amd64])\nInst libgpm2 (1.20.7-11+b2 Debian:13.8/stable [amd64])\nConf libncursesw6 (6.5+20250216-2 Debian:13.8/stable [amd64])\nConf nano (8.4-1+deb13u1 Debian:13.8/stable [amd64])\nConf libgpm2 (1.20.7-11+b2 Debian:13.8/stable [amd64])\n";
    /// `apt-get -s -q install -- gzip ca-certificates` : déjà installés.
    const APT30_ALREADY: &str = "Reading package lists...\nBuilding dependency tree...\nReading state information...\ngzip is already the newest version (1.13-1+deb13u1).\nca-certificates is already the newest version (20250419+deb13u1).\n0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.\n";
    /// `apt-get -s -q remove -- gzip cowsay+` : « + » installe cowsay.
    const APT30_REMOVE_PLUS: &str = "Reading package lists...\nThe following packages will be REMOVED:\n  gzip\nThe following NEW packages will be installed:\n  cowsay perl\n0 upgraded, 2 newly installed, 1 to remove and 0 not upgraded.\nRemv gzip [1.13-1+deb13u1]\nInst perl (5.40.1-6+deb13u1 Debian:13.8/stable [amd64])\nInst cowsay (3.03+dfsg2-8 Debian:13.8/stable [all])\nConf perl (5.40.1-6+deb13u1 Debian:13.8/stable [amd64])\nConf cowsay (3.03+dfsg2-8 Debian:13.8/stable [all])\n";
    /// `apt-get -s -q remove -- g++` alors que g++ n'est pas installé.
    const APT30_NOT_INSTALLED: &str = "Reading package lists...\nBuilding dependency tree...\nReading state information...\nPackage 'g++' is not installed, so not removed\n0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.\n";
    /// `apt-get -s -q -o APT::Cmd::Pattern-Only=true install -- zstd.`
    const APT30_PATTERN_ONLY: &str =
        "E: Unable to locate package zstd.\nE: Couldn't find any package by glob 'zstd.'\n";

    #[test]
    fn plan_parsing_on_real_apt_3_0_output() {
        let p = AptPlan::parse(APT30_INSTALL_HYPHEN);
        assert_eq!(p.removals, ["apt"]);
        assert!(p.installs.is_empty());
        let p = AptPlan::parse(APT30_INSTALL_PLUS);
        assert_eq!(p.installs, ["libncursesw6", "nano", "libgpm2"]);
        assert!(p.removals.is_empty());
        let p = AptPlan::parse(APT30_ALREADY);
        assert_eq!(p.already, ["gzip", "ca-certificates"]);
        let p = AptPlan::parse(APT30_REMOVE_PLUS);
        assert_eq!(p.removals, ["gzip"]);
        assert_eq!(p.installs, ["perl", "cowsay"]);
        let p = AptPlan::parse(APT30_NOT_INSTALLED);
        assert_eq!(p.not_installed, ["g++"]);
        let p = AptPlan::parse("Inst wine32:i386 (10.0 Debian [i386])\nRemv a:amd64 [1]\nRemv a [1]\n");
        assert_eq!(p.installs, ["wine32"]);
        assert_eq!(p.removals, ["a"], "doublons retirés");
    }

    #[test]
    fn install_simulates_then_runs_update_only_when_lists_are_stale() {
        let (_d, cfg) = ctx_parts();
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok(GIMP_SIM));
        runner.on("/usr/bin/apt-get -y", CmdOutput::ok(INSTALL_OUT));
        let r = install(&ctx(&runner, &cfg), &["gimp".into()]);
        assert!(r.ok, "{r:?}");
        assert_eq!(
            runner.lines(),
            [
                "/usr/bin/apt-get -q update".to_string(),
                format!("{SIM} install -- gimp"),
                format!("{REAL_INSTALL} gimp"),
            ]
        );
        assert!(r.message.contains("Installation terminée : gimp (2 paquets installés"), "{}", r.message);
        assert_eq!(r.data.unwrap()["newly_installed"], 2);

        fresh_lists(&cfg);
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok("Inst gimp (2.10 x)\nvim is already the newest version (2:9.1).\n"));
        assert!(install(&ctx(&runner, &cfg), &["gimp".into(), "vim".into()]).ok);
        assert!(!runner.ran("/usr/bin/apt-get -q update"));
        assert!(runner.lines()[1].ends_with("install -- gimp vim"));
    }

    #[test]
    fn install_with_trailing_hyphen_never_removes() {
        // Vulnérabilité corrigée : « Installer : openssh-server- » retirait sshd.
        let (_d, cfg) = ctx_parts();
        fresh_lists(&cfg);
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok(APT30_INSTALL_HYPHEN.replace("apt", "openssh-server")));
        let r = install(&ctx(&runner, &cfg), &["openssh-server-".into()]);
        assert!(!r.ok);
        assert!(
            r.message.starts_with("Installation refusée : elle retirerait des paquets installés (openssh-server)"),
            "{}",
            r.message
        );
        assert!(!runner.ran("/usr/bin/apt-get -y"), "{:?}", runner.lines());
    }

    #[test]
    fn install_requires_exact_package_names() {
        let (_d, cfg) = ctx_parts();
        fresh_lists(&cfg);
        // Suffixe « + » réinterprété par apt.
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok(APT30_INSTALL_PLUS));
        let r = install(&ctx(&runner, &cfg), &["nano+".into()]);
        assert!(!r.ok);
        assert!(r.message.contains("« nano+ » ne désigne pas exactement"), "{}", r.message);
        assert!(!runner.ran("/usr/bin/apt-get -y"));
        // Paquet virtuel remplacé silencieusement par son fournisseur.
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok("Inst zlib1g-dev (1:1.3 Debian [amd64])\n"));
        let r = install(&ctx(&runner, &cfg), &["libz-dev".into()]);
        assert!(!r.ok);
        assert!(!runner.ran("/usr/bin/apt-get -y"));
        // Nom contenant « . » : jamais d'expression régulière (Pattern-Only), donc introuvable.
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::fail(100, APT30_PATTERN_ONLY));
        let r = install(&ctx(&runner, &cfg), &["zstd.".into()]);
        assert!(!r.ok);
        assert!(r.message.starts_with("Paquet introuvable : « zstd. »"), "{}", r.message);
        assert_eq!(runner.lines(), [format!("{SIM} install -- zstd.")]);
        // g++ est un vrai nom exact : accepté.
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok("Inst g++ (4:14.2.0-1 Debian:13.8/stable [amd64])\n"));
        assert!(install(&ctx(&runner, &cfg), &["g++".into()]).ok);
        assert_eq!(runner.lines()[1], format!("{REAL_INSTALL} g++"));
        // Qualificatif d'architecture : comparé sans lui.
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok("Inst nano (8.4 Debian [amd64])\n"));
        assert!(install(&ctx(&runner, &cfg), &["nano:amd64".into()]).ok);
    }

    #[test]
    fn install_reports_already_installed_and_errors_in_french() {
        let (_d, cfg) = ctx_parts();
        fresh_lists(&cfg);
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok("vim is already the newest version (2:9.1).\n"));
        runner.on(
            "/usr/bin/apt-get -y",
            CmdOutput::ok("vim is already the newest version (2:9.1).\n0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.\n"),
        );
        let r = install(&ctx(&runner, &cfg), &["vim".into()]);
        assert_eq!(r.message, "Déjà installé : vim.");
        assert_eq!(r.data.unwrap()["already_installed"][0], "vim");

        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::fail(100, "E: Unable to locate package gimpp\n"));
        let r = install(&ctx(&runner, &cfg), &["gimpp".into()]);
        assert!(!r.ok);
        assert!(r.message.starts_with("Paquet introuvable : « gimpp »"), "{}", r.message);

        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok(GIMP_SIM));
        runner.on(
            "/usr/bin/apt-get -y",
            CmdOutput::fail(100, "E: Could not get lock /var/lib/dpkg/lock-frontend. It is held by process 42\n"),
        );
        assert!(install(&ctx(&runner, &cfg), &["gimp".into()]).message.contains("occupé"));

        // L'état a changé entre la simulation et l'exécution : --no-remove arrête apt.
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok(GIMP_SIM));
        runner.on(
            "/usr/bin/apt-get -y",
            CmdOutput::fail(100, "E: Packages need to be removed but remove is disabled.\n"),
        );
        let r = install(&ctx(&runner, &cfg), &["gimp".into()]);
        assert_eq!(r.message, "Installation refusée : elle retirerait des paquets déjà installés.");
    }

    #[test]
    fn interrupted_dpkg_is_repaired_once() {
        let (_d, cfg) = ctx_parts();
        fresh_lists(&cfg);
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok(GIMP_SIM));
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = attempts.clone();
        runner.hook(move |cmd| {
            if cmd.program == bin::APT_GET && cmd.args.first().is_some_and(|x| x == "-y") {
                if a.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    return Some(CmdOutput::fail(
                        100,
                        "E: dpkg was interrupted, you must manually run 'dpkg --configure -a'",
                    ));
                }
                return Some(CmdOutput::ok(INSTALL_OUT));
            }
            None
        });
        assert!(install(&ctx(&runner, &cfg), &["gimp".into()]).ok);
        assert_eq!(runner.count("/usr/bin/dpkg --configure -a"), 1);
        assert_eq!(runner.count("/usr/bin/apt-get -y"), 2);
    }

    #[test]
    fn remove_simulates_and_refuses_cascades_to_essentials() {
        let (_d, cfg) = ctx_parts();
        let runner = FakeRunner::new();
        runner.on(
            SIM,
            CmdOutput::ok("Remv xorg [1:7.7]\nRemv xorgxrdp [1:0.10]\nRemv xrdp [0.10]\n0 upgraded, 0 newly installed, 3 to remove and 0 not upgraded.\n"),
        );
        let r = remove(&ctx(&runner, &cfg), &["xorg".into()]);
        assert!(!r.ok);
        assert!(r.message.contains("essentiels (xorgxrdp, xrdp)"), "{}", r.message);
        assert_eq!(runner.lines(), [format!("{SIM} remove -- xorg")]);

        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok("Remv gimp [2.10]\nRemv gimp-data [2.10]\n"));
        let r = remove(&ctx(&runner, &cfg), &["gimp".into(), "gimp-data".into()]);
        assert!(r.ok, "{r:?}");
        assert_eq!(r.message, "Désinstallation terminée : 2 paquets retirés (gimp, gimp-data).");
        assert_eq!(runner.lines()[1], "/usr/bin/apt-get -y -q -o APT::Cmd::Pattern-Only=true remove -- gimp gimp-data");
        assert!(!runner.lines().iter().any(|l| l.contains("purge")));

        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok(APT30_NOT_INSTALLED));
        let r = remove(&ctx(&runner, &cfg), &["g++".into()]);
        assert!(r.ok);
        assert!(r.message.starts_with("Rien à désinstaller"));
        assert_eq!(runner.lines().len(), 1);
    }

    #[test]
    fn remove_never_touches_unnamed_packages() {
        let (_d, cfg) = ctx_parts();
        // Vulnérabilité corrigée : « fonts-. » (expression régulière) retirait 81 paquets.
        // Avec Pattern-Only apt ne l'interprète plus ; si une sortie de ce genre revenait
        // malgré tout, le broker refuserait les paquets non nommés.
        let runner = FakeRunner::new();
        let many: String = (0..40).map(|i| format!("Remv fonts-x{i} [1]\n")).collect();
        runner.on(SIM, CmdOutput::ok(format!("{many}Remv ffmpeg [7]\n")));
        let r = remove(&ctx(&runner, &cfg), &["fonts-.".into()]);
        assert!(!r.ok);
        assert!(
            r.message.contains("paquets non demandés (fonts-x0,") && r.message.contains("et 26 autres"),
            "{}",
            r.message
        );
        assert_eq!(runner.lines().len(), 1);

        // Dépendances inverses : à nommer explicitement.
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok("Remv wine [10]\nRemv wine64 [10]\n"));
        let r = remove(&ctx(&runner, &cfg), &["wine64".into()]);
        assert!(!r.ok);
        assert!(r.message.contains("non demandés (wine)"), "{}", r.message);

        // Suffixe « + » : apt installerait.
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok(APT30_REMOVE_PLUS));
        let r = remove(&ctx(&runner, &cfg), &["gzip".into(), "cowsay+".into()]);
        assert!(!r.ok);
        assert!(r.message.contains("installerait des paquets (perl, cowsay)"), "{}", r.message);
        assert_eq!(runner.lines().len(), 1);

        // Suffixe « - » : « gzip- » retirerait gzip, qui n'a pas été nommé.
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok("Remv gzip [1.13]\n"));
        assert!(!remove(&ctx(&runner, &cfg), &["gzip-".into()]).ok);

        // « foo- » alors que foo n'est pas installé : nom inexact.
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok("Package 'foo' is not installed, so not removed\n"));
        let r = remove(&ctx(&runner, &cfg), &["foo-".into()]);
        assert!(!r.ok);
        assert!(r.message.contains("« foo- » ne désigne pas exactement"), "{}", r.message);
        assert_eq!(runner.lines().len(), 1);
    }

    #[test]
    fn protection_rules() {
        for p in ["xrdp", "osmose", "osmose-base", "linux-image-6.12.12-cloud-amd64", "grub-pc", "systemd:amd64"] {
            assert!(is_protected(p), "{p}");
        }
        for p in ["gimp", "vim", "libreoffice-writer"] {
            assert!(!is_protected(p), "{p}");
        }
        assert_eq!(parse_removals("Remv a:amd64 [1]\nRemv b [2]\nInst c\nRemv c"), ["a", "b", "c"]);
        assert_eq!(parse_summary(INSTALL_OUT), Some((0, 2, 0, 3)));
        assert_eq!(short_list(&["a".into(), "b".into(), "c".into()], 2), "a, b et 1 autre");
    }

    #[test]
    fn stale_detection() {
        let (_d, cfg) = ctx_parts();
        assert!(lists_are_stale(&cfg));
        std::fs::create_dir_all(&cfg.apt_lists_dir).unwrap();
        std::fs::write(cfg.apt_lists_dir.join("lock"), "").unwrap();
        assert!(lists_are_stale(&cfg), "le verrou seul ne compte pas");
        let f = cfg.apt_lists_dir.join("x_InRelease");
        std::fs::write(&f, "x").unwrap();
        assert!(!lists_are_stale(&cfg));
        let set_age = |p: &std::path::Path, hours: u64| {
            let t = SystemTime::now() - Duration::from_secs(hours * 3600);
            std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
        };
        set_age(&f, 25);
        assert!(lists_are_stale(&cfg));
        // Horodatage d'apt (Ubuntu, unattended-upgrades) récent : index à jour.
        let periodic = cfg.apt_periodic_stamp();
        std::fs::create_dir_all(periodic.parent().unwrap()).unwrap();
        std::fs::write(&periodic, "").unwrap();
        assert!(!lists_are_stale(&cfg));
        set_age(&periodic, 30);
        assert!(lists_are_stale(&cfg));
        // Sans fichier d'index, les horodatages ne suffisent pas.
        std::fs::remove_file(&f).unwrap();
        std::fs::create_dir_all(&cfg.cache_dir).unwrap();
        std::fs::write(cfg.apt_update_stamp(), "").unwrap();
        assert!(lists_are_stale(&cfg));
    }

    #[test]
    fn successful_update_is_remembered_even_if_apt_keeps_old_file_dates() {
        // Cas réel (apt 3.0.4, trixie) : après `apt-get update`, l'InRelease garde la date
        // Last-Modified du serveur (des jours), ou n'est pas touché (304).
        let (_d, cfg) = ctx_parts();
        std::fs::create_dir_all(&cfg.apt_lists_dir).unwrap();
        let f = cfg.apt_lists_dir.join("deb.debian.org_debian_dists_trixie_InRelease");
        std::fs::write(&f, "x").unwrap();
        let old = SystemTime::now() - Duration::from_secs(12 * 24 * 3600);
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(old).unwrap();
        let runner = FakeRunner::new();
        runner.on(SIM, CmdOutput::ok(GIMP_SIM));
        assert!(install(&ctx(&runner, &cfg), &["gimp".into()]).ok);
        assert_eq!(runner.count("/usr/bin/apt-get -q update"), 1);
        assert!(cfg.apt_update_stamp().exists());
        assert!(install(&ctx(&runner, &cfg), &["gimp".into()]).ok);
        assert_eq!(runner.count("/usr/bin/apt-get -q update"), 1, "pas de 2e mise à jour");

        // Une mise à jour en échec n'écrit pas d'horodatage.
        let (_d2, cfg2) = ctx_parts();
        let runner = FakeRunner::new();
        runner.on("/usr/bin/apt-get -q update", CmdOutput::fail(100, "E: Failed to fetch x\n"));
        runner.on(SIM, CmdOutput::ok(GIMP_SIM));
        let r = install(&ctx(&runner, &cfg2), &["gimp".into()]);
        assert!(r.ok);
        assert!(r.message.contains("Remarque : mise à jour des index impossible"), "{}", r.message);
        assert!(!cfg2.apt_update_stamp().exists());
    }
}
