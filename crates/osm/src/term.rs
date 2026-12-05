//! Terminal : affichage sûr, questions oui/non, saisie masquée, QR code.

use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::sync::OnceLock;

use nix::sys::termios::{self, LocalFlags, SetArg, Termios};
use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};
use tokio::sync::{Mutex, mpsc};

/// Longueur maximale d'une ligne lue au clavier.
const MAX_LINE: usize = 16 * 1024;

/// Retire les caractères de contrôle (séquences d'échappement ANSI, retour chariot, contrôles
/// C1, inversions bidirectionnelles) d'un texte venu du modèle, du journal ou du réseau :
/// il ne doit jamais pouvoir piloter le terminal. Les sauts de ligne et tabulations restent.
pub fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            c == '\n'
                || c == '\t'
                || !(c.is_control()
                    || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        })
        .collect()
}

/// Réponse affirmative à une question « [o/N] » (non par défaut).
pub fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "o" | "oui" | "y" | "yes")
}

type Lines = Mutex<mpsc::UnboundedReceiver<String>>;

/// Lecteur unique de l'entrée standard (fil dédié) : une lecture abandonnée (Ctrl-C, signal
/// reçu entre-temps) ne fait jamais perdre la ligne suivante à une autre lecture.
fn lines() -> &'static Lines {
    static LINES: OnceLock<Lines> = OnceLock::new();
    LINES.get_or_init(|| {
        let (tx, rx) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            let stdin = io::stdin();
            let mut lock = stdin.lock();
            loop {
                let mut buf = Vec::new();
                match (&mut lock).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if buf.len() > MAX_LINE && !buf.ends_with(b"\n") {
                            // Ligne trop longue : le reste est ignoré.
                            let mut sink = Vec::new();
                            let _ = lock.read_until(b'\n', &mut sink);
                        }
                        let line = String::from_utf8_lossy(&buf).trim_end_matches(['\n', '\r']).to_string();
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Mutex::new(rx)
    })
}

/// Ligne suivante de l'entrée standard (`None` en fin de flux).
pub async fn read_line() -> Option<String> {
    lines().lock().await.recv().await
}

fn prompt(text: &str) {
    let mut err = io::stderr();
    let _ = write!(err, "{text}");
    let _ = err.flush();
}

/// Pose une question oui/non (non par défaut, et non si l'entrée est fermée).
pub async fn confirm(question: &str) -> bool {
    prompt(&format!("{question} [o/N] "));
    match read_line().await {
        Some(l) => is_yes(&l),
        None => {
            eprintln!();
            false
        }
    }
}

/// Désactive l'écho du terminal tant que la valeur existe.
struct EchoOff {
    saved: Termios,
}

impl EchoOff {
    fn new() -> Option<Self> {
        let stdin = io::stdin();
        let saved = termios::tcgetattr(&stdin).ok()?;
        let mut t = saved.clone();
        t.local_flags.remove(LocalFlags::ECHO);
        t.local_flags.insert(LocalFlags::ECHONL);
        termios::tcsetattr(&stdin, SetArg::TCSANOW, &t).ok()?;
        Some(Self { saved })
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(io::stdin(), SetArg::TCSANOW, &self.saved);
    }
}

/// Lit un secret (clé API) sans l'afficher. Si l'entrée standard n'est pas un terminal, la
/// première ligne est lue telle quelle (ex. `osm login openai < cle.txt`).
/// `Err(Interrupted)` sur Ctrl-C, le terminal étant toujours restauré.
pub async fn read_secret(label: &str) -> io::Result<Option<String>> {
    let tty = io::stdin().is_terminal();
    prompt(label);
    let guard = if tty { EchoOff::new() } else { None };
    let line = tokio::select! {
        l = read_line() => l,
        _ = tokio::signal::ctrl_c() => {
            drop(guard);
            eprintln!();
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
    };
    drop(guard);
    if !tty {
        eprintln!();
    }
    Ok(line.map(|l| l.trim().to_string()).filter(|l| !l.is_empty()))
}

/// QR code en caractères Unicode (deux modules par caractère), pour un terminal.
pub fn qr(text: &str) -> Option<String> {
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L).ok()?;
    Some(code.render::<Dense1x2>().dark_color(Dense1x2::Light).light_color(Dense1x2::Dark).quiet_zone(true).build())
}

/// Ligne de conseil `ssh -L` pour une session SSH (`SSH_CONNECTION`) : la page de retour
/// `http://localhost:<port>/…` du navigateur de l'utilisateur atteint alors cette machine.
pub fn ssh_tunnel_hint(ssh_connection: Option<&str>, user: &str, port: u16) -> Option<String> {
    let mut it = ssh_connection?.split_whitespace();
    let (_client, _cport, server, sport) = (it.next()?, it.next()?, it.next()?, it.next()?);
    let server: std::net::IpAddr = server.parse().ok()?;
    let sport: u16 = sport.parse().ok()?;
    let user_ok = !user.is_empty()
        && user.len() <= 32
        && user.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !user.starts_with('-');
    let target = if user_ok { format!("{user}@{server}") } else { server.to_string() };
    let port_opt = if sport == 22 { String::new() } else { format!(" -p {sport}") };
    Some(format!("ssh -N -L {port}:127.0.0.1:{port}{port_opt} {target}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_terminal_controls() {
        assert_eq!(sanitize("a\x1b[31mrouge\x1b[0m\n\tb"), "a[31mrouge[0m\n\tb");
        assert_eq!(sanitize("ligne\rremplacée"), "ligneremplacée");
        assert_eq!(sanitize("x\u{9b}31m\u{7}"), "x31m");
        assert_eq!(sanitize("abc\u{202e}fed"), "abcfed");
        assert_eq!(sanitize("Élodie ✓ 10 Go"), "Élodie ✓ 10 Go");
    }

    #[test]
    fn yes_no_answers() {
        for y in ["o", "O", "oui", " Oui ", "y", "yes"] {
            assert!(is_yes(y), "{y}");
        }
        for n in ["", "n", "non", "no", "ouii", "peut-être", "1"] {
            assert!(!is_yes(n), "{n}");
        }
    }

    #[test]
    fn qr_renders_blocks() {
        let q = qr("https://auth.openai.com/oauth/authorize?client_id=x&state=y").unwrap();
        assert!(q.lines().count() > 10);
        assert!(q.chars().any(|c| matches!(c, '▀' | '▄' | '█')));
    }

    #[test]
    fn ssh_hint() {
        assert_eq!(
            ssh_tunnel_hint(Some("203.0.113.5 51000 198.51.100.7 22"), "alice", 1455).as_deref(),
            Some("ssh -N -L 1455:127.0.0.1:1455 alice@198.51.100.7")
        );
        assert_eq!(
            ssh_tunnel_hint(Some("2001:db8::5 51000 2001:db8::7 2222"), "bob", 1455).as_deref(),
            Some("ssh -N -L 1455:127.0.0.1:1455 -p 2222 bob@2001:db8::7")
        );
        assert_eq!(
            ssh_tunnel_hint(Some("1.2.3.4 1 5.6.7.8 22"), "-oProxyCommand=x", 1455).as_deref(),
            Some("ssh -N -L 1455:127.0.0.1:1455 5.6.7.8")
        );
        assert_eq!(ssh_tunnel_hint(None, "alice", 1455), None);
        assert_eq!(ssh_tunnel_hint(Some("garbage"), "alice", 1455), None);
        assert_eq!(ssh_tunnel_hint(Some("1.2.3.4 1 not-an-ip 22"), "alice", 1455), None);
    }
}
