//! Exécution de programmes (sans shell, délai et sortie bornés).

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;

use crate::config::Config;

/// Sortie d'un programme.
#[derive(Debug)]
pub struct Output {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
}

/// Lance `program args…` (stdin fermé, stderr ignoré), lit au plus `max_out` octets de sa
/// sortie et l'attend au plus `timeout` (puis le tue).
pub async fn run(program: &Path, args: &[OsString], timeout: Duration, max_out: usize) -> io::Result<Output> {
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = child.stdout.take().ok_or_else(|| io::Error::other("sortie indisponible"))?;
    let work = async {
        let mut buf = Vec::new();
        (&mut stdout).take(max_out as u64).read_to_end(&mut buf).await?;
        // Le reste de la sortie est ignoré (sans bloquer le programme).
        let mut sink = [0u8; 8192];
        while stdout.read(&mut sink).await? > 0 {}
        let status = child.wait().await?;
        Ok::<_, io::Error>(Output { success: status.success(), code: status.code(), stdout: buf })
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(r) => r,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "délai dépassé")),
    }
}

/// Mode de lancement dans une unité utilisateur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitMode {
    /// Programme graphique : l'unité vit tant qu'un processus du groupe tourne.
    Detached,
    /// Attendre la fin (code de sortie du programme), au plus le délai donné.
    Wait(Duration),
}

/// Arguments de `systemd-run` pour lancer `argv` dans une unité utilisateur transitoire.
pub fn systemd_run_args(argv: &[OsString], mode: UnitMode) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec!["--user".into(), "--collect".into(), "--quiet".into()];
    match mode {
        // Sans ExitType=cgroup, systemd arrêterait l'application dès la fin du lanceur
        // (gtk-launch rend la main aussitôt).
        UnitMode::Detached => {
            a.push("--property=ExitType=cgroup".into());
        }
        UnitMode::Wait(_) => a.push("--wait".into()),
    }
    a.push("--".into());
    a.extend(argv.iter().cloned());
    a
}

/// Lance `argv` hors du cgroup d'osmosed (`systemd-run --user`). Sans `systemd-run`
/// (environnement minimal), le programme est lancé directement dans son propre groupe.
pub async fn spawn_user_unit(cfg: &Config, argv: &[OsString], mode: UnitMode) -> Result<(), String> {
    let Some(program) = argv.first() else {
        return Err("commande vide".into());
    };
    if cfg.systemd_run.is_file() {
        let wait = match mode {
            UnitMode::Detached => Duration::from_secs(20),
            UnitMode::Wait(d) => d,
        };
        return match run(&cfg.systemd_run, &systemd_run_args(argv, mode), wait, 64 * 1024).await {
            Ok(o) if o.success => Ok(()),
            Ok(o) => Err(match o.code {
                Some(c) => format!("le programme s'est terminé avec le code {c}"),
                None => "le programme a été interrompu".into(),
            }),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => Err("délai dépassé".into()),
            Err(e) => Err(format!("systemd-run : {e}")),
        };
    }
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("lancement impossible : {e}"))?;
    match mode {
        // L'enfant n'est pas attendu : tokio le récupère en arrière-plan.
        UnitMode::Detached => Ok(()),
        UnitMode::Wait(d) => match tokio::time::timeout(d, child.wait()).await {
            Ok(Ok(s)) if s.success() => Ok(()),
            Ok(Ok(s)) => Err(format!("le programme s'est terminé avec le code {}", s.code().unwrap_or(-1))),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("délai dépassé (l'opération continue peut-être en arrière-plan)".into()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemd_run_arguments() {
        let argv: Vec<OsString> = vec!["/usr/bin/gtk-launch".into(), "org.gnome.Calculator".into()];
        let a = systemd_run_args(&argv, UnitMode::Detached);
        let s: Vec<String> = a.iter().map(|x| x.to_string_lossy().into_owned()).collect();
        assert_eq!(
            s,
            [
                "--user",
                "--collect",
                "--quiet",
                "--property=ExitType=cgroup",
                "--",
                "/usr/bin/gtk-launch",
                "org.gnome.Calculator"
            ]
        );
        let w = systemd_run_args(&argv, UnitMode::Wait(Duration::from_secs(1)));
        assert!(w.iter().any(|x| x == "--wait"));
        // L'argument « -- » précède toujours la commande.
        let pos = w.iter().position(|x| x == "--").unwrap();
        assert_eq!(w[pos + 1], "/usr/bin/gtk-launch");
    }

    #[tokio::test]
    async fn run_bounds_output_and_time() {
        let o = run(Path::new("/bin/echo"), &["bonjour".into()], Duration::from_secs(5), 3).await.unwrap();
        assert!(o.success);
        assert_eq!(o.stdout, b"bon");
        let e = run(Path::new("/bin/sleep"), &["5".into()], Duration::from_millis(100), 10).await.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(run(Path::new("/nonexistent/x"), &[], Duration::from_secs(1), 10).await.is_err());
    }
}
