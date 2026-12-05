//! Outils `run_windows_app` et `apply_wine_fix`, délégués à `osmose-winrun`
//! (lancé hors du cgroup d'osmosed par `systemd-run --user`).

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use osmose_proto::broker::ActionResult;
use osmose_proto::wine::WineFix;
use serde_json::json;

use super::cmd::{UnitMode, spawn_user_unit};
use crate::config::Config;

/// Délai d'application d'un correctif (winetricks peut télécharger des composants).
pub const FIX_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// Vérifie que `path` désigne un fichier existant dans le dossier personnel (liens résolus).
pub fn check_home_path(home: &Path, path: &str) -> Result<std::path::PathBuf, String> {
    let real = std::fs::canonicalize(path).map_err(|_| format!("Fichier introuvable : {path}"))?;
    let home = std::fs::canonicalize(home).map_err(|_| "Dossier personnel introuvable.".to_string())?;
    if !real.starts_with(&home) || real == home {
        return Err("Le programme doit se trouver dans votre dossier personnel.".into());
    }
    if !real.is_file() {
        return Err(format!("« {path} » n'est pas un fichier."));
    }
    Ok(real)
}

pub fn run_argv(cfg: &Config, real: &Path) -> Vec<OsString> {
    vec![cfg.winrun.clone().into_os_string(), "run".into(), real.as_os_str().to_os_string()]
}

pub fn fix_argv(cfg: &Config, app_id: &str, fix: &WineFix) -> Result<Vec<OsString>, String> {
    let fix_json = serde_json::to_string(fix).map_err(|e| e.to_string())?;
    Ok(vec![cfg.winrun.clone().into_os_string(), "fix".into(), app_id.into(), fix_json.into()])
}

pub async fn run(cfg: &Config, path: &str) -> ActionResult {
    let real = match check_home_path(&cfg.home, path) {
        Ok(p) => p,
        Err(e) => return ActionResult::err(e),
    };
    if !cfg.winrun.is_file() {
        return ActionResult::err("Le lanceur d'applications Windows (osmose-winrun) est absent.");
    }
    match spawn_user_unit(cfg, &run_argv(cfg, &real), UnitMode::Detached).await {
        Ok(()) => {
            let mut r = ActionResult::ok(format!(
                "Programme Windows lancé : {}. Sa fenêtre peut mettre un moment à apparaître.",
                real.display()
            ));
            r.data = Some(json!({ "path": real }));
            r
        }
        Err(e) => ActionResult::err(format!("Impossible de lancer le programme Windows : {e}")),
    }
}

pub async fn fix(cfg: &Config, app_id: &str, fix: &WineFix) -> ActionResult {
    if !cfg.winrun.is_file() {
        return ActionResult::err("Le lanceur d'applications Windows (osmose-winrun) est absent.");
    }
    let argv = match fix_argv(cfg, app_id, fix) {
        Ok(a) => a,
        Err(e) => return ActionResult::err(e),
    };
    match spawn_user_unit(cfg, &argv, UnitMode::Wait(FIX_TIMEOUT)).await {
        Ok(()) => {
            let mut r = ActionResult::ok(format!("Correctif appliqué à « {app_id} » : {}.", fix.describe_fr()));
            r.data = Some(json!({ "app_id": app_id, "fix": fix }));
            r
        }
        Err(e) => ActionResult::err(format!("Le correctif n'a pas pu être appliqué à « {app_id} » : {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmose_proto::wine::DllMode;

    #[test]
    fn home_confinement() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join("Downloads")).unwrap();
        std::fs::write(home.join("Downloads/setup.exe"), b"MZ").unwrap();
        std::fs::write(dir.path().join("outside.exe"), b"MZ").unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside.exe"), home.join("link.exe")).unwrap();
        let ok = check_home_path(&home, home.join("Downloads/setup.exe").to_str().unwrap()).unwrap();
        assert!(ok.ends_with("Downloads/setup.exe"));
        assert!(check_home_path(&home, dir.path().join("outside.exe").to_str().unwrap()).is_err());
        assert!(check_home_path(&home, home.join("link.exe").to_str().unwrap()).is_err(), "lien vers l'extérieur");
        assert!(check_home_path(&home, home.join("Downloads").to_str().unwrap()).is_err(), "répertoire");
        assert!(check_home_path(&home, home.join("absent.exe").to_str().unwrap()).is_err());
    }

    #[test]
    fn winrun_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::under(dir.path());
        cfg.winrun = "/usr/bin/osmose-winrun".into();
        let a = fix_argv(&cfg, "notepad", &WineFix::DllOverride { dll: "d3d9".into(), mode: DllMode::Native }).unwrap();
        assert_eq!(a[0], "/usr/bin/osmose-winrun");
        assert_eq!(a[1], "fix");
        assert_eq!(a[2], "notepad");
        let v: serde_json::Value = serde_json::from_str(a[3].to_str().unwrap()).unwrap();
        assert_eq!(v, json!({"kind": "dll_override", "dll": "d3d9", "mode": "native"}));
        let r = run_argv(&cfg, Path::new("/home/u/a b.exe"));
        assert_eq!(r, ["/usr/bin/osmose-winrun", "run", "/home/u/a b.exe"]);
    }

    #[tokio::test]
    async fn fix_reports_winrun_exit_status() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::under(dir.path());
        let fake = dir.path().join("winrun");
        let log = dir.path().join("args");
        std::fs::write(&fake, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n[ \"$2\" = ok ]\n", log.display()))
            .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        cfg.winrun = fake;
        let f = WineFix::VirtualDesktop { enabled: true };
        assert!(fix(&cfg, "ok", &f).await.ok);
        let args = std::fs::read_to_string(&log).unwrap();
        assert_eq!(args, "fix\nok\n{\"kind\":\"virtual_desktop\",\"enabled\":true}\n");
        assert!(!fix(&cfg, "ko", &f).await.ok);
    }
}
