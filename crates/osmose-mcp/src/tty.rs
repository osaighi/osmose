//! Repli sur le terminal de l'utilisateur (`/dev/tty`) quand osmosed ne répond pas.
//!
//! Claude Code lance `osmose-mcp` avec des tubes sur stdin/stdout ; le terminal de contrôle
//! reste celui de l'utilisateur. On n'y lit que si notre groupe de processus est au premier
//! plan (sinon SIGTTIN arrêterait le processus), sans jamais modifier les réglages du terminal.
//! Toute absence de réponse vaut refus.

use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::termios::{FlushArg, LocalFlags, tcflush, tcgetattr};
use nix::unistd::{getpgrp, tcgetpgrp};
use serde_json::Value;

/// Réponse obtenue sur le terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtyAnswer {
    Yes,
    No,
    /// Pas de terminal utilisable.
    Unavailable,
}

/// Dialogue de repli avec l'utilisateur.
pub trait Terminal: Send + Sync + 'static {
    /// Demande l'autorisation pour l'action décrite par `summary` (français).
    fn confirm(&self, summary: &str) -> impl Future<Output = TtyAnswer> + Send;
    /// Affiche des données réservées à l'utilisateur ; `false` si impossible.
    fn show_user_only(&self, payload: &Value) -> impl Future<Output = bool> + Send;
}

const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);
const SHOW_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_SUMMARY_CHARS: usize = 300;

/// Terminal de contrôle réel.
pub struct DevTty {
    path: PathBuf,
    /// Un seul dialogue à la fois (appels d'outils concurrents).
    lock: tokio::sync::Mutex<()>,
}

impl Default for DevTty {
    fn default() -> Self {
        Self { path: PathBuf::from("/dev/tty"), lock: tokio::sync::Mutex::new(()) }
    }
}

impl Terminal for DevTty {
    async fn confirm(&self, summary: &str) -> TtyAnswer {
        let _one_at_a_time = self.lock.lock().await;
        let path = self.path.clone();
        let summary = summary.to_owned();
        tokio::task::spawn_blocking(move || match open_foreground_tty(&path) {
            Some(mut f) => prompt_on(&mut f, &summary, CONFIRM_TIMEOUT),
            None => TtyAnswer::Unavailable,
        })
        .await
        .unwrap_or(TtyAnswer::Unavailable)
    }

    async fn show_user_only(&self, payload: &Value) -> bool {
        let _one_at_a_time = self.lock.lock().await;
        let path = self.path.clone();
        let payload = payload.clone();
        tokio::task::spawn_blocking(move || match open_foreground_tty(&path) {
            Some(mut f) => show_on(&mut f, &payload, SHOW_TIMEOUT),
            None => false,
        })
        .await
        .unwrap_or(false)
    }
}

/// Ouvre le terminal de contrôle, seulement si notre groupe de processus est au premier plan.
fn open_foreground_tty(path: &Path) -> Option<File> {
    let f = OpenOptions::new().read(true).write(true).custom_flags(nix::libc::O_NOCTTY).open(path).ok()?;
    (tcgetpgrp(&f).ok()? == getpgrp()).then_some(f)
}

/// Neutralise caractères de contrôle et de mise en forme bidirectionnelle (anti-usurpation
/// d'affichage), et borne la longueur.
pub fn sanitize_line(s: &str, max_chars: usize) -> String {
    let mut out: String =
        s.chars().map(|c| if c.is_control() || is_bidi_control(c) { ' ' } else { c }).take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Texte multiligne pour un terminal éventuellement en mode brut : `\n` → `\r\n`, autres
/// caractères de contrôle supprimés.
pub fn to_terminal_block(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 16);
    for c in s.chars() {
        if c == '\n' {
            out.push_str("\r\n");
        } else if c == '\t' {
            out.push_str("    ");
        } else if !c.is_control() && !is_bidi_control(c) {
            out.push(c);
        }
    }
    out
}

/// Réponse affirmative ?
pub fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "o" | "oui" | "y" | "yes")
}

/// Lit une ligne courte (≤ 16 octets) jusqu'à Entrée. `None` : délai dépassé, fin de flux,
/// Ctrl-C / Ctrl-D, ou erreur.
fn read_line(f: &mut File, timeout: Duration) -> Option<String> {
    // Terminal en mode brut (cas de Claude Code) : pas d'écho, on le fait nous-mêmes.
    let echo = tcgetattr(&*f).map(|t| !t.local_flags.contains(LocalFlags::ECHO)).unwrap_or(false);
    let deadline = Instant::now() + timeout;
    let mut line: Vec<u8> = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let slice = u16::try_from(left.as_millis().min(10_000)).unwrap_or(10_000);
        let ready = {
            let mut fds = [PollFd::new(f.as_fd(), PollFlags::POLLIN)];
            match poll(&mut fds, slice) {
                Ok(n) => n > 0,
                Err(Errno::EINTR) => false,
                Err(_) => return None,
            }
        };
        if !ready {
            continue;
        }
        let mut buf = [0u8; 64];
        let n = match f.read(&mut buf) {
            Ok(0) => return None,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        for &c in &buf[..n] {
            match c {
                b'\r' | b'\n' => return Some(String::from_utf8_lossy(&line).into_owned()),
                0x03 | 0x04 => return None,
                0x7f | 0x08 => {
                    if line.pop().is_some() && echo {
                        let _ = f.write_all(b"\x08 \x08");
                    }
                }
                c if c >= 0x20 && line.len() < 16 => {
                    line.push(c);
                    if echo {
                        let _ = f.write_all(&[c]);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Pose la question sur `f` (terminal déjà ouvert).
pub fn prompt_on(f: &mut File, summary: &str, timeout: Duration) -> TtyAnswer {
    // Pas de réponse tapée d'avance.
    let _ = tcflush(&*f, FlushArg::TCIFLUSH);
    let prompt = format!(
        "\r\n[Osmose] Claude demande l'autorisation d'effectuer cette action sur le système :\r\n    {}\r\n\
         (Le service Osmose de votre session ne répond pas : la confirmation se fait ici.)\r\n\
         Autoriser ? Tapez « o » puis Entrée pour accepter, Entrée seule pour refuser [o/N] : ",
        sanitize_line(summary, MAX_SUMMARY_CHARS)
    );
    if f.write_all(prompt.as_bytes()).and_then(|()| f.flush()).is_err() {
        return TtyAnswer::Unavailable;
    }
    let (answer, note) = match read_line(f, timeout) {
        Some(a) if is_yes(&a) => (TtyAnswer::Yes, "Autorisé."),
        Some(_) => (TtyAnswer::No, "Refusé."),
        None => (TtyAnswer::No, "Pas de réponse : action refusée."),
    };
    let _ = write!(f, "\r\n[Osmose] {note}\r\n");
    answer
}

/// Affiche une configuration privée (`user_only`) puis attend Entrée (ou le délai).
pub fn show_on(f: &mut File, payload: &Value, timeout: Duration) -> bool {
    let Some(config) = payload.get("config").and_then(Value::as_str) else {
        return false;
    };
    let filename = sanitize_line(payload.get("filename").and_then(Value::as_str).unwrap_or("osmose.conf"), 80);
    let qr = payload.get("qr_utf8").and_then(Value::as_str).unwrap_or("");
    let text = format!(
        "\r\n[Osmose] Configuration de l'appareil ({filename}). Elle est confidentielle : \
         ne la partagez pas et ne la recopiez pas dans la conversation.\r\n\r\n{}\r\n{}\r\n\
         Scannez ce QR code avec l'application WireGuard, ou enregistrez la configuration \
         ci-dessus dans un fichier « {filename} ».\r\nAppuyez sur Entrée une fois terminé : ",
        to_terminal_block(config),
        to_terminal_block(qr),
    );
    if f.write_all(text.as_bytes()).and_then(|()| f.flush()).is_err() {
        return false;
    }
    let _ = read_line(f, timeout);
    let _ = f.write_all(b"\r\n");
    true
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::fd::OwnedFd;

    use nix::pty::openpty;
    use serde_json::json;

    use super::*;

    #[test]
    fn yes_words() {
        for y in ["o", "O", " oui ", "y", "YES"] {
            assert!(is_yes(y), "{y}");
        }
        for n in ["", "n", "non", "ok", "oo", "o o"] {
            assert!(!is_yes(n), "{n}");
        }
    }

    #[test]
    fn sanitizing() {
        assert_eq!(sanitize_line("a\x1b[2Jb\nc", 50), "a [2Jb c");
        assert_eq!(sanitize_line("x\u{202E}y", 50), "x y");
        assert_eq!(sanitize_line("abcdef", 3), "abc…");
        assert_eq!(to_terminal_block("a\nb\x1b\tc"), "a\r\nb    c");
    }

    fn pty() -> (File, File) {
        let p = openpty(None, None).expect("openpty");
        let master: OwnedFd = p.master;
        let slave: OwnedFd = p.slave;
        (File::from(master), File::from(slave))
    }

    fn drain(master: &mut File) -> String {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let mut fds = [PollFd::new(master.as_fd(), PollFlags::POLLIN)];
            if poll(&mut fds, 200u16).unwrap_or(0) == 0 {
                break;
            }
            match master.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn prompt_accepts_o_and_refuses_otherwise() {
        for (typed, expected) in
            [("o\r", TtyAnswer::Yes), ("oui\n", TtyAnswer::Yes), ("n\r", TtyAnswer::No), ("\r", TtyAnswer::No)]
        {
            let (mut master, mut slave) = pty();
            let input = typed.to_string();
            let t = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                master.write_all(input.as_bytes()).unwrap();
                let shown = drain(&mut master);
                (master, shown)
            });
            let ans = prompt_on(&mut slave, "Installer\x1b[31m gimp", Duration::from_secs(10));
            let (_m, shown) = t.join().unwrap();
            assert_eq!(ans, expected, "{typed:?}");
            assert!(shown.contains("Installer [31m gimp"), "{shown}");
            assert!(!shown.contains('\x1b'));
        }
    }

    #[test]
    fn prompt_times_out_as_refusal() {
        let (_master, mut slave) = pty();
        assert_eq!(prompt_on(&mut slave, "x", Duration::from_millis(300)), TtyAnswer::No);
    }

    #[test]
    fn ctrl_c_refuses() {
        let (mut master, mut slave) = pty();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            master.write_all(b"o\x03").unwrap();
            master
        });
        // Le terminal pty est en mode canonique par défaut : Ctrl-C y est un signal pour le
        // groupe de premier plan, pas un octet ; on désactive ISIG pour simuler le mode brut.
        let mut t_attr = tcgetattr(&slave).unwrap();
        t_attr.local_flags.remove(LocalFlags::ISIG | LocalFlags::ICANON | LocalFlags::ECHO);
        nix::sys::termios::tcsetattr(&slave, nix::sys::termios::SetArg::TCSANOW, &t_attr).unwrap();
        assert_eq!(prompt_on(&mut slave, "x", Duration::from_secs(10)), TtyAnswer::No);
        drop(t.join());
    }

    #[test]
    fn show_prints_config_and_waits_for_enter() {
        let (mut master, mut slave) = pty();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let shown = drain(&mut master);
            master.write_all(b"\r").unwrap();
            (master, shown)
        });
        let payload = json!({
            "filename": "osmose-tel.conf",
            "config": "[Interface]\nAddress = 10.77.0.2/32\n",
            "qr_utf8": "\u{2580}\u{2584}\n",
            "qr_svg": "<svg/>"
        });
        assert!(show_on(&mut slave, &payload, Duration::from_secs(10)));
        let (_m, shown) = t.join().unwrap();
        assert!(shown.contains("Address = 10.77.0.2/32"), "{shown}");
        assert!(shown.contains("osmose-tel.conf"));
        assert!(shown.contains('\u{2580}'));
        assert!(!shown.contains("<svg"));
        assert!(!show_on(&mut slave, &json!({ "autre": 1 }), Duration::from_millis(10)));
    }
}
