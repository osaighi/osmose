//! Exécution de commandes **sans shell**.
//!
//! - binaires désignés par chemin absolu ([`bin`]) ;
//! - arguments séparés (jamais d'interpolation dans une chaîne de commande) ;
//! - environnement vidé puis réduit à `PATH`, `LANG`, `DEBIAN_FRONTEND` ;
//! - `stdin` fermé, sauf donnée explicite (clé privée pour `wg pubkey`, jamais journalisée) ;
//! - délai maximal : à échéance, `SIGTERM` puis `SIGKILL` au groupe de processus ;
//! - sorties plafonnées (on garde la fin, la plus utile pour les erreurs).
//!
//! Le trait [`CommandRunner`] permet aux tests de remplacer l'exécution réelle par un
//! enregistreur.

use std::fmt;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// `PATH` des commandes lancées (les scripts de maintenance des paquets en ont besoin).
pub const PATH_ENV: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

/// Binaires appelés (Debian 13, `/usr` fusionné).
pub mod bin {
    pub const APT_GET: &str = "/usr/bin/apt-get";
    pub const APT_HELPER: &str = "/usr/lib/apt/apt-helper";
    pub const PRLIMIT: &str = "/usr/bin/prlimit";
    pub const DPKG: &str = "/usr/bin/dpkg";
    pub const WG: &str = "/usr/bin/wg";
    pub const WG_QUICK: &str = "/usr/bin/wg-quick";
    pub const NFT: &str = "/usr/sbin/nft";
    pub const SYSTEMCTL: &str = "/usr/bin/systemctl";
    pub const JOURNALCTL: &str = "/usr/bin/journalctl";
    pub const TIMEDATECTL: &str = "/usr/bin/timedatectl";
    pub const LOCALECTL: &str = "/usr/bin/localectl";
    pub const LOCALE_GEN: &str = "/usr/sbin/locale-gen";
    pub const LOCALE: &str = "/usr/bin/locale";
}

/// Taille maximale conservée par flux de sortie.
const OUTPUT_CAP: usize = 1024 * 1024;

/// Commande à exécuter.
pub struct Cmd {
    pub program: &'static str,
    pub args: Vec<String>,
    /// Donnée envoyée sur l'entrée standard (peut être secrète : jamais affichée).
    pub stdin: Option<Vec<u8>>,
    pub timeout: Duration,
}

impl Cmd {
    pub fn new<I, S>(program: &'static str, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program,
            args: args.into_iter().map(Into::into).collect(),
            stdin: None,
            timeout: Duration::from_secs(60),
        }
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn stdin(mut self, data: Vec<u8>) -> Self {
        self.stdin = Some(data);
        self
    }

    /// Ligne de commande lisible (sans l'entrée standard).
    pub fn display(&self) -> String {
        std::iter::once(self.program).chain(self.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
    }
}

impl fmt::Debug for Cmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cmd")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("stdin", &self.stdin.as_ref().map(|_| "<masqué>"))
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl Drop for Cmd {
    fn drop(&mut self) {
        if let Some(s) = self.stdin.as_mut() {
            s.fill(0);
        }
    }
}

/// Résultat d'une commande.
#[derive(Clone, Default)]
pub struct CmdOutput {
    /// Code de sortie (`None` si tué par un signal).
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl CmdOutput {
    pub fn success(&self) -> bool {
        !self.timed_out && self.status == Some(0)
    }

    /// Sortie réussie avec `stdout` (pour les faux exécuteurs).
    pub fn ok(stdout: impl Into<String>) -> Self {
        Self { status: Some(0), stdout: stdout.into(), ..Default::default() }
    }

    /// Échec avec `code` et `stderr` (pour les faux exécuteurs).
    pub fn fail(code: i32, stderr: impl Into<String>) -> Self {
        Self { status: Some(code), stderr: stderr.into(), ..Default::default() }
    }

    /// Première ligne d'erreur utile (`E: …` d'apt, sinon dernière ligne non vide de stderr).
    pub fn error_line(&self) -> String {
        let pick = |s: &str| {
            s.lines()
                .map(str::trim)
                .find(|l| l.starts_with("E:"))
                .map(str::to_string)
                .or_else(|| s.lines().map(str::trim).rfind(|l| !l.is_empty()).map(str::to_string))
        };
        let line = pick(&self.stderr).or_else(|| pick(&self.stdout)).unwrap_or_default();
        let mut line: String = line.chars().filter(|c| !c.is_control()).collect();
        if line.chars().count() > 300 {
            line = line.chars().take(300).collect::<String>() + "…";
        }
        line
    }

    /// Description française d'un échec (code, délai, message).
    pub fn failure_fr(&self) -> String {
        if self.timed_out {
            return "délai dépassé, commande interrompue".into();
        }
        let code = self.status.map_or_else(|| "signal".to_string(), |c| c.to_string());
        let line = self.error_line();
        if line.is_empty() { format!("code {code}") } else { format!("code {code} : {line}") }
    }
}

impl fmt::Debug for CmdOutput {
    // Les sorties peuvent contenir des clés (wg genkey, wg-quick strip) : longueurs seulement.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CmdOutput")
            .field("status", &self.status)
            .field("stdout_len", &self.stdout.len())
            .field("stderr_len", &self.stderr.len())
            .field("timed_out", &self.timed_out)
            .finish()
    }
}

/// Exécuteur de commandes (réel ou factice).
pub trait CommandRunner: Send + Sync {
    /// Exécute `cmd`. `Err` = la commande n'a pas pu être lancée (binaire absent…).
    fn run(&self, cmd: &Cmd) -> io::Result<CmdOutput>;
}

/// Exécuteur réel.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRunner;

struct Capture {
    buf: Vec<u8>,
    done: bool,
}

fn spawn_reader<R: Read + Send + 'static>(src: Option<R>) -> Arc<Mutex<Capture>> {
    let cap = Arc::new(Mutex::new(Capture { buf: Vec::new(), done: src.is_none() }));
    if let Some(mut src) = src {
        let c = Arc::clone(&cap);
        thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match src.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut g = c.lock().unwrap_or_else(|e| e.into_inner());
                        g.buf.extend_from_slice(&chunk[..n]);
                        if g.buf.len() > 2 * OUTPUT_CAP {
                            let excess = g.buf.len() - OUTPUT_CAP;
                            g.buf.drain(..excess);
                        }
                    }
                }
            }
            c.lock().unwrap_or_else(|e| e.into_inner()).done = true;
        });
    }
    cap
}

fn take_capture(cap: &Arc<Mutex<Capture>>, deadline: Instant) -> String {
    // Un processus petit-enfant (démon lancé par un script de paquet) peut garder le tube
    // ouvert : on n'attend la fin de lecture que jusqu'à `deadline`.
    loop {
        let g = cap.lock().unwrap_or_else(|e| e.into_inner());
        if g.done || Instant::now() >= deadline {
            let start = g.buf.len().saturating_sub(OUTPUT_CAP);
            return String::from_utf8_lossy(&g.buf[start..]).into_owned();
        }
        drop(g);
        thread::sleep(Duration::from_millis(20));
    }
}

fn signal_group(pid: u32, sig: nix::sys::signal::Signal) {
    if let Ok(pid) = i32::try_from(pid) {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), sig);
    }
}

impl CommandRunner for SystemRunner {
    fn run(&self, cmd: &Cmd) -> io::Result<CmdOutput> {
        if !cmd.program.starts_with('/') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "chemin de binaire non absolu"));
        }
        let mut c = Command::new(cmd.program);
        c.args(&cmd.args)
            .env_clear()
            .env("PATH", PATH_ENV)
            .env("LANG", "C.UTF-8")
            .env("DEBIAN_FRONTEND", "noninteractive")
            .current_dir("/")
            .stdin(if cmd.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Groupe de processus propre : permet de tout arrêter à l'échéance (apt → dpkg → scripts),
            // et d'isoler les enfants du SIGTERM envoyé au broker (KillMode=mixed).
            .process_group(0);
        let mut child = c.spawn()?;
        let pid = child.id();

        let writer = match (child.stdin.take(), cmd.stdin.as_ref()) {
            (Some(mut pipe), Some(data)) => {
                let mut data = data.clone();
                Some(thread::spawn(move || {
                    let _ = pipe.write_all(&data);
                    data.fill(0);
                }))
            }
            _ => None,
        };
        let out = spawn_reader(child.stdout.take());
        let err = spawn_reader(child.stderr.take());

        let deadline = Instant::now() + cmd.timeout;
        let mut timed_out = false;
        let status = loop {
            if let Some(st) = child.try_wait()? {
                break Some(st);
            }
            if Instant::now() >= deadline {
                timed_out = true;
                signal_group(pid, nix::sys::signal::Signal::SIGTERM);
                let grace = Instant::now() + Duration::from_secs(10);
                let st = loop {
                    if let Some(st) = child.try_wait()? {
                        break Some(st);
                    }
                    if Instant::now() >= grace {
                        signal_group(pid, nix::sys::signal::Signal::SIGKILL);
                        break child.wait().ok();
                    }
                    thread::sleep(Duration::from_millis(50));
                };
                break st;
            }
            thread::sleep(Duration::from_millis(25));
        };
        if let Some(w) = writer {
            let _ = w.join();
        }
        let read_deadline = Instant::now() + Duration::from_secs(5);
        Ok(CmdOutput {
            status: status.and_then(|s| s.code()),
            stdout: take_capture(&out, read_deadline),
            stderr: take_capture(&err, read_deadline),
            timed_out,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_is_cleared() {
        let out = SystemRunner.run(&Cmd::new("/usr/bin/env", Vec::<String>::new())).unwrap();
        assert!(out.success());
        let mut vars: Vec<&str> = out.stdout.lines().collect();
        vars.sort();
        assert_eq!(vars, ["DEBIAN_FRONTEND=noninteractive", "LANG=C.UTF-8", format!("PATH={PATH_ENV}").as_str()]);
    }

    #[test]
    fn arguments_are_not_interpreted_by_a_shell() {
        let out = SystemRunner.run(&Cmd::new("/bin/echo", ["$(id)", "a;b", "|"])).unwrap();
        assert_eq!(out.stdout, "$(id) a;b |\n");
    }

    #[test]
    fn stdin_is_passed_and_closed() {
        let out = SystemRunner.run(&Cmd::new("/bin/cat", Vec::<String>::new()).stdin(b"secret\n".to_vec())).unwrap();
        assert_eq!(out.stdout, "secret\n");
        // Sans donnée : stdin = /dev/null, `cat` se termine immédiatement.
        let out = SystemRunner.run(&Cmd::new("/bin/cat", Vec::<String>::new())).unwrap();
        assert!(out.success() && out.stdout.is_empty());
    }

    #[test]
    fn timeout_kills_the_process_group() {
        let start = Instant::now();
        let out = SystemRunner.run(&Cmd::new("/bin/sleep", ["30"]).timeout(Duration::from_millis(200))).unwrap();
        assert!(out.timed_out);
        assert!(!out.success());
        assert!(start.elapsed() < Duration::from_secs(8));
        assert_eq!(out.failure_fr(), "délai dépassé, commande interrompue");
    }

    #[test]
    fn relative_programs_are_refused() {
        assert!(SystemRunner.run(&Cmd::new("ls", Vec::<String>::new())).is_err());
    }

    #[test]
    fn failure_description_prefers_apt_error_lines() {
        let out = CmdOutput::fail(100, "W: something\nE: Unable to locate package foo\nE: other\n");
        assert_eq!(out.failure_fr(), "code 100 : E: Unable to locate package foo");
        let out = CmdOutput::fail(1, "first\nlast line\n\n");
        assert_eq!(out.failure_fr(), "code 1 : last line");
    }

    #[test]
    fn debug_never_prints_secrets() {
        let c = Cmd::new(bin::WG, ["pubkey"]).stdin(b"PRIVATEKEY".to_vec());
        assert!(!format!("{c:?}").contains("PRIVATEKEY"));
        let o = CmdOutput::ok("PRIVATEKEY");
        assert!(!format!("{o:?}").contains("PRIVATEKEY"));
    }
}
