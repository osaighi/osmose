//! Réglages et maintenance du système : fuseau horaire, langue, clavier, nettoyage,
//! redémarrage de services, lecture du journal, unités en échec.

use std::path::Path;
use std::time::Duration;

use osmose_proto::broker::{ActionResult, AllowedService};
use serde_json::json;

use super::{Ctx, keep_tail};
use crate::fsutil;
use crate::runner::{Cmd, bin};

const CTL_TIMEOUT: Duration = Duration::from_secs(90);
const LOCALE_GEN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const CLEAN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Taille maximale du texte de journal renvoyé.
pub const JOURNAL_MAX_BYTES: usize = 64 * 1024;

/// Fuseau horaire : doit désigner un fichier sous `/usr/share/zoneinfo` (après résolution
/// des liens), puis `timedatectl set-timezone`.
pub fn set_timezone(ctx: &Ctx<'_>, tz: &str) -> ActionResult {
    let unknown = || ActionResult::err(format!("Fuseau horaire inconnu : « {tz} »."));
    let Ok(base) = std::fs::canonicalize(&ctx.cfg.zoneinfo_dir) else {
        return ActionResult::err("Base des fuseaux horaires (tzdata) introuvable.");
    };
    let Ok(target) = std::fs::canonicalize(base.join(tz)) else {
        return unknown();
    };
    if !target.starts_with(&base) || !target.is_file() {
        return unknown();
    }
    let out = ctx.run(&Cmd::new(bin::TIMEDATECTL, ["set-timezone", tz]).timeout(CTL_TIMEOUT));
    if !out.success() {
        return ActionResult::err(format!("Changement de fuseau horaire impossible ({}).", out.failure_fr()));
    }
    let mut r = ActionResult::ok(format!("Fuseau horaire réglé sur {tz}."));
    r.data = Some(json!({"timezone": tz}));
    r
}

fn normalize_locale(s: &str) -> String {
    s.trim().to_ascii_lowercase().replace('-', "")
}

/// La langue figure-t-elle dans `/usr/share/i18n/SUPPORTED` (si le fichier existe) ?
fn locale_supported(path: &Path, locale: &str) -> Result<bool, String> {
    match fsutil::read_opt(path) {
        Ok(None) => Ok(true),
        Ok(Some(text)) => Ok(text.lines().any(|l| l.split_whitespace().next() == Some(locale))),
        Err(e) => Err(format!("Liste des langues illisible : {e}.")),
    }
}

/// Active `<locale> UTF-8` dans le contenu de `/etc/locale.gen` (décommente ou ajoute).
pub fn enable_in_locale_gen(content: &str, locale: &str) -> String {
    let wanted = format!("{locale} UTF-8");
    let mut found = false;
    let mut lines: Vec<String> = content
        .lines()
        .map(|l| {
            let bare = l.trim_start_matches('#').trim();
            if !found && bare == wanted {
                found = true;
                wanted.clone()
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        lines.push(wanted);
    }
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

/// Langue du système : génère la locale si besoin puis `localectl set-locale LANG=…`.
pub fn set_locale(ctx: &Ctx<'_>, locale: &str) -> ActionResult {
    match locale_supported(&ctx.cfg.supported_locales, locale) {
        Ok(true) => {}
        Ok(false) => {
            return ActionResult::err(format!("Langue non prise en charge : « {locale} »."));
        }
        Err(e) => return ActionResult::err(e),
    }
    let listed = ctx.run(&Cmd::new(bin::LOCALE, ["-a"]).timeout(CTL_TIMEOUT));
    let wanted = normalize_locale(locale);
    let generated = listed.success() && listed.stdout.lines().any(|l| normalize_locale(l) == wanted);
    let mut generated_now = false;
    if !generated {
        let current = match fsutil::read_opt(&ctx.cfg.locale_gen) {
            Ok(c) => c.unwrap_or_default(),
            Err(e) => {
                return ActionResult::err(format!("Lecture de /etc/locale.gen impossible : {e}."));
            }
        };
        let updated = enable_in_locale_gen(&current, locale);
        if updated != current
            && let Err(e) = fsutil::write_atomic(&ctx.cfg.locale_gen, updated.as_bytes(), 0o644)
        {
            return ActionResult::err(format!("Écriture de /etc/locale.gen impossible : {e}."));
        }
        let out = ctx.run(&Cmd::new(bin::LOCALE_GEN, Vec::<String>::new()).timeout(LOCALE_GEN_TIMEOUT));
        if !out.success() {
            return ActionResult::err(format!("Génération de la langue {locale} impossible ({}).", out.failure_fr()));
        }
        generated_now = true;
    }
    let out =
        ctx.run(&Cmd::new(bin::LOCALECTL, ["set-locale".to_string(), format!("LANG={locale}")]).timeout(CTL_TIMEOUT));
    if !out.success() {
        return ActionResult::err(format!("Changement de langue impossible ({}).", out.failure_fr()));
    }
    let mut r =
        ActionResult::ok(format!("Langue du système réglée sur {locale}. Elle s'appliquera aux nouvelles sessions."));
    r.data = Some(json!({"locale": locale, "generated": generated_now}));
    r
}

/// Clavier : `localectl set-x11-keymap -- <disposition> "" <variante>`.
///
/// `--` est indispensable : localectl permute ses arguments (getopt), une variante comme
/// `--help` (acceptée par l'expression régulière du contrat) serait sinon lue comme une
/// option, et localectl réussirait sans rien changer. Par prudence, une variante qui
/// commence par `-` est de toute façon refusée (aucune variante XKB réelle n'en a).
pub fn set_keyboard(ctx: &Ctx<'_>, layout: &str, variant: Option<&str>) -> ActionResult {
    if layout.starts_with('-') || variant.is_some_and(|v| v.starts_with('-')) {
        return ActionResult::err(format!("Disposition du clavier invalide : « {} ».", variant.unwrap_or(layout)));
    }
    let mut args = vec!["set-x11-keymap".to_string(), "--".to_string(), layout.to_string()];
    if let Some(v) = variant {
        args.push(String::new());
        args.push(v.to_string());
    }
    let out = ctx.run(&Cmd::new(bin::LOCALECTL, args).timeout(CTL_TIMEOUT));
    if !out.success() {
        return ActionResult::err(format!("Changement de clavier impossible ({}).", out.failure_fr()));
    }
    let label = match variant {
        Some(v) => format!("{layout} ({v})"),
        None => layout.to_string(),
    };
    let mut r = ActionResult::ok(format!(
        "Disposition du clavier réglée sur {label}. Elle s'appliquera aux nouvelles sessions graphiques."
    ));
    r.data = Some(json!({"layout": layout, "variant": variant}));
    r
}

/// Espace disponible (octets) sur le système de fichiers de `path`.
fn free_bytes(path: &Path) -> Option<u64> {
    let s = nix::sys::statvfs::statvfs(path).ok()?;
    Some((s.blocks_available() as u64).saturating_mul(s.fragment_size() as u64))
}

/// Taille lisible en français (virgule décimale).
pub fn human_size(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let mb = bytes as f64 / MIB;
    if mb >= 1024.0 {
        format!("{:.1} Go", mb / 1024.0).replace('.', ",")
    } else {
        format!("{mb:.1} Mo").replace('.', ",")
    }
}

/// Nettoyage : cache apt, journaux anciens, téléchargements temporaires d'Osmose.
pub fn clean(ctx: &Ctx<'_>) -> ActionResult {
    let before = free_bytes(&ctx.cfg.disk_root);
    let mut problems = Vec::new();
    let apt = ctx.run(&Cmd::new(bin::APT_GET, ["clean"]).timeout(CLEAN_TIMEOUT));
    if !apt.success() {
        problems.push(format!("apt-get clean : {}", apt.failure_fr()));
    }
    let journal =
        ctx.run(&Cmd::new(bin::JOURNALCTL, ["--vacuum-size=50M", "--vacuum-time=14d"]).timeout(CLEAN_TIMEOUT));
    if !journal.success() {
        problems.push(format!("journalctl : {}", journal.failure_fr()));
    }
    // Restes éventuels de téléchargements interrompus (`wine-*`), jamais autre chose.
    if let Ok(entries) = std::fs::read_dir(&ctx.cfg.cache_dir) {
        for e in entries.flatten() {
            if e.file_name().to_string_lossy().starts_with("wine-")
                && e.file_type().map(|t| t.is_dir()).unwrap_or(false)
            {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    let after = free_bytes(&ctx.cfg.disk_root);
    let freed = match (before, after) {
        (Some(b), Some(a)) => Some(a.saturating_sub(b)),
        _ => None,
    };
    let mut message = match freed {
        Some(f) => format!("Nettoyage terminé : {} libérés.", human_size(f)),
        None => "Nettoyage terminé.".to_string(),
    };
    if let Some(a) = after {
        message.push_str(&format!(" Espace disponible : {}.", human_size(a)));
    }
    if !problems.is_empty() {
        message.push_str(&format!(" Problèmes : {}.", problems.join(" ; ")));
    }
    let mut r = if apt.success() || journal.success() { ActionResult::ok(message) } else { ActionResult::err(message) };
    r.data = Some(json!({"freed_bytes": freed, "free_bytes": after}));
    r
}

/// `systemctl restart <unité autorisée>`.
pub fn restart_service(ctx: &Ctx<'_>, service: AllowedService) -> ActionResult {
    let unit = service.unit();
    let out = ctx.run(&Cmd::new(bin::SYSTEMCTL, ["restart", unit]).timeout(CTL_TIMEOUT));
    if !out.success() {
        return ActionResult::err(format!("Redémarrage de {unit} impossible ({}).", out.failure_fr()));
    }
    let mut r = ActionResult::ok(format!("Service {unit} redémarré."));
    r.data = Some(json!({"unit": unit}));
    r
}

/// Fin du journal **système** (lecture seule). Le contenu est une donnée non fiable.
///
/// `--system` : jamais les journaux personnels des utilisateurs (journalctl lancé en root
/// les inclurait sinon). L'appelant doit pouvoir lire lui-même le journal système
/// (vérifié par le service avant l'appel : root ou groupes osmose-admin, adm, systemd-journal).
pub fn journal_tail(ctx: &Ctx<'_>, unit: Option<&str>, priority: Option<u8>, lines: u32) -> ActionResult {
    // Formes « --option=valeur » : une valeur ne peut jamais être prise pour une option.
    let mut args =
        vec!["--no-pager".to_string(), "--system".into(), "-o".into(), "short-iso".into(), format!("--lines={lines}")];
    if let Some(u) = unit {
        args.push(format!("--unit={u}"));
    }
    if let Some(p) = priority {
        args.push(format!("--priority={p}"));
    }
    let out = ctx.run(&Cmd::new(bin::JOURNALCTL, args).timeout(Duration::from_secs(60)));
    if !out.success() {
        return ActionResult::err(format!("Lecture du journal impossible ({}).", out.failure_fr()));
    }
    let text = keep_tail(&out.stdout, JOURNAL_MAX_BYTES);
    let count = text.lines().count();
    let mut r = ActionResult::ok(match unit {
        Some(u) => format!("{count} ligne(s) du journal de {u}."),
        None => format!("{count} ligne(s) du journal système."),
    });
    r.data =
        Some(json!({"unit": unit, "priority": priority, "text": text, "truncated": text.len() < out.stdout.len()}));
    r
}

/// Unités systemd en échec.
pub fn failed_units(ctx: &Ctx<'_>) -> ActionResult {
    let out =
        ctx.run(&Cmd::new(bin::SYSTEMCTL, ["--failed", "--plain", "--no-legend", "--no-pager"]).timeout(CTL_TIMEOUT));
    if !out.success() {
        return ActionResult::err(format!("Liste des services en échec indisponible ({}).", out.failure_fr()));
    }
    let units: Vec<serde_json::Value> = out
        .stdout
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let unit = it.next()?.trim_start_matches(['●', '*']);
            let unit = if unit.is_empty() { it.next()? } else { unit };
            let load = it.next().unwrap_or("");
            let active = it.next().unwrap_or("");
            let sub = it.next().unwrap_or("");
            let description = it.collect::<Vec<_>>().join(" ");
            Some(json!({"unit": unit, "load": load, "active": active, "sub": sub, "description": description}))
        })
        .collect();
    let names: Vec<&str> = units.iter().filter_map(|u| u["unit"].as_str()).collect();
    let mut r = ActionResult::ok(if names.is_empty() {
        "Aucun service en échec.".to_string()
    } else {
        format!("{} service(s) en échec : {}.", names.len(), names.join(", "))
    });
    r.data = Some(json!({"units": units}));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::runner::CmdOutput;
    use crate::testutil::FakeRunner;

    fn setup() -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::under(dir.path());
        (dir, cfg)
    }

    #[test]
    fn timezone_must_resolve_inside_zoneinfo() {
        let (dir, cfg) = setup();
        std::fs::create_dir_all(cfg.zoneinfo_dir.join("Europe")).unwrap();
        std::fs::write(cfg.zoneinfo_dir.join("Europe/Paris"), "TZif").unwrap();
        std::fs::write(dir.path().join("outside"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside"), cfg.zoneinfo_dir.join("Evil")).unwrap();
        std::os::unix::fs::symlink(".", cfg.zoneinfo_dir.join("posix")).unwrap();
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(set_timezone(&ctx, "Europe/Paris").ok);
        assert!(set_timezone(&ctx, "posix/Europe/Paris").ok);
        assert!(!set_timezone(&ctx, "Evil").ok);
        assert!(!set_timezone(&ctx, "Europe").ok, "un répertoire n'est pas un fuseau");
        assert!(!set_timezone(&ctx, "Mars/Olympus").ok);
        assert_eq!(
            runner.lines(),
            ["/usr/bin/timedatectl set-timezone Europe/Paris", "/usr/bin/timedatectl set-timezone posix/Europe/Paris"]
        );
    }

    #[test]
    fn locale_is_generated_when_missing() {
        let (_d, cfg) = setup();
        std::fs::create_dir_all(cfg.locale_gen.parent().unwrap()).unwrap();
        std::fs::write(&cfg.locale_gen, "# en_US.UTF-8 UTF-8\n# fr_FR.UTF-8 UTF-8\n").unwrap();
        let runner = FakeRunner::new();
        runner.on("/usr/bin/locale -a", CmdOutput::ok("C\nC.utf8\nPOSIX\nen_US.utf8\n"));
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = set_locale(&ctx, "fr_FR.UTF-8");
        assert!(r.ok, "{r:?}");
        assert_eq!(std::fs::read_to_string(&cfg.locale_gen).unwrap(), "# en_US.UTF-8 UTF-8\nfr_FR.UTF-8 UTF-8\n");
        assert_eq!(
            runner.lines(),
            ["/usr/bin/locale -a", "/usr/sbin/locale-gen", "/usr/bin/localectl set-locale LANG=fr_FR.UTF-8"]
        );

        // Déjà générée : pas de locale-gen.
        let runner = FakeRunner::new();
        runner.on("/usr/bin/locale -a", CmdOutput::ok("C.utf8\nen_US.utf8\n"));
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(set_locale(&ctx, "en_US.UTF-8").ok);
        assert!(!runner.ran("/usr/sbin/locale-gen"));
    }

    #[test]
    fn unsupported_locale_is_refused() {
        let (_d, cfg) = setup();
        std::fs::create_dir_all(cfg.supported_locales.parent().unwrap()).unwrap();
        std::fs::write(&cfg.supported_locales, "fr_FR.UTF-8 UTF-8\nen_US.UTF-8 UTF-8\n").unwrap();
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(!set_locale(&ctx, "xx_XX.UTF-8").ok);
        assert!(runner.lines().is_empty());
        assert_eq!(enable_in_locale_gen("", "de_DE.UTF-8"), "de_DE.UTF-8 UTF-8\n");
        assert_eq!(enable_in_locale_gen("de_DE.UTF-8 UTF-8\n", "de_DE.UTF-8"), "de_DE.UTF-8 UTF-8\n");
    }

    #[test]
    fn keyboard_arguments() {
        let (_d, cfg) = setup();
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(set_keyboard(&ctx, "fr", Some("oss")).ok);
        assert!(set_keyboard(&ctx, "us", None).ok);
        let calls = runner.calls.lock().unwrap().clone();
        assert_eq!(calls[0].args, ["set-x11-keymap", "--", "fr", "", "oss"]);
        assert_eq!(calls[1].args, ["set-x11-keymap", "--", "us"]);
        // Une variante qui ressemble à une option est refusée sans lancer localectl
        // (« --help » faisait réussir localectl sans rien changer).
        for v in ["--help", "--no-convert", "-h"] {
            let r = set_keyboard(&ctx, "fr", Some(v));
            assert!(!r.ok, "{v}");
            assert!(r.message.contains(v), "{}", r.message);
        }
        assert_eq!(runner.lines().len(), 2);
    }

    #[test]
    fn journal_uses_bound_option_values() {
        let (_d, cfg) = setup();
        let runner = FakeRunner::new();
        runner.on("/usr/bin/journalctl", CmdOutput::ok("l1\nl2\n"));
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = journal_tail(&ctx, Some("-xrdp.service"), Some(3), 50);
        assert!(r.ok);
        assert_eq!(
            runner.lines()[0],
            "/usr/bin/journalctl --no-pager --system -o short-iso --lines=50 --unit=-xrdp.service --priority=3"
        );
        assert_eq!(r.data.unwrap()["text"], "l1\nl2\n");
        let r = journal_tail(&ctx, None, None, 10);
        assert_eq!(runner.lines()[1], "/usr/bin/journalctl --no-pager --system -o short-iso --lines=10");
        assert_eq!(r.message, "2 ligne(s) du journal système.");
    }

    #[test]
    fn failed_units_are_parsed() {
        let (_d, cfg) = setup();
        let runner = FakeRunner::new();
        runner.on(
            "/usr/bin/systemctl --failed",
            CmdOutput::ok("xrdp.service loaded failed failed xrdp daemon\nfoo.mount loaded failed failed /foo\n"),
        );
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = failed_units(&ctx);
        assert_eq!(r.message, "2 service(s) en échec : xrdp.service, foo.mount.");
        assert_eq!(r.data.unwrap()["units"][0]["description"], "xrdp daemon");
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert_eq!(failed_units(&ctx).message, "Aucun service en échec.");
    }

    #[test]
    fn restart_and_clean() {
        let (_d, cfg) = setup();
        std::fs::create_dir_all(cfg.cache_dir.join("wine-abc")).unwrap();
        std::fs::create_dir_all(cfg.cache_dir.join("keep")).unwrap();
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert_eq!(restart_service(&ctx, AllowedService::Wireguard).message, "Service wg-quick@wg0.service redémarré.");
        let r = clean(&ctx);
        assert!(r.ok);
        assert!(r.message.starts_with("Nettoyage terminé : "), "{}", r.message);
        assert!(!cfg.cache_dir.join("wine-abc").exists());
        assert!(cfg.cache_dir.join("keep").exists());
        assert_eq!(
            runner.lines(),
            [
                "/usr/bin/systemctl restart wg-quick@wg0.service",
                "/usr/bin/apt-get clean",
                "/usr/bin/journalctl --vacuum-size=50M --vacuum-time=14d",
            ]
        );
        assert_eq!(human_size(5 * 1024 * 1024 + 512 * 1024), "5,5 Mo");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3,0 Go");
    }
}
