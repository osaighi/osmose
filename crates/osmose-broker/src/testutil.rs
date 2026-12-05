//! Faux exécuteur de commandes pour les tests unitaires (compilé seulement en test).

use std::collections::HashMap;
use std::io;
use std::sync::Mutex;

use crate::runner::{Cmd, CmdOutput, CommandRunner, bin};

/// Commande enregistrée (sans le contenu de stdin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    pub program: String,
    pub args: Vec<String>,
    pub had_stdin: bool,
}

impl Recorded {
    pub fn line(&self) -> String {
        std::iter::once(self.program.as_str()).chain(self.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
    }
}

type Hook = Box<dyn Fn(&Cmd) -> Option<CmdOutput> + Send + Sync>;

/// Enregistre chaque commande et renvoie des réponses programmées.
///
/// Par défaut : `wg genkey` renvoie une clé déterministe différente à chaque appel,
/// `wg pubkey` dérive une « clé publique » de l'entrée, tout le reste réussit sans sortie.
pub struct FakeRunner {
    pub calls: Mutex<Vec<Recorded>>,
    rules: Mutex<Vec<(String, CmdOutput)>>,
    hooks: Mutex<Vec<Hook>>,
    counter: Mutex<u8>,
}

/// Clé WireGuard factice valide (44 caractères base64, 32 octets).
pub fn fake_key(seed: u8) -> String {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s: String = (0..42).map(|i| alphabet[(seed as usize * 7 + i * 3) % 64] as char).collect();
    s.push('A');
    s.push('=');
    s
}

/// « Clé publique » factice dérivée d'une clé privée factice.
pub fn fake_pub(private: &str) -> String {
    let body: String = private.trim().chars().take(42).collect::<Vec<_>>().into_iter().rev().collect();
    format!("{body}E=")
}

impl Default for FakeRunner {
    fn default() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            rules: Mutex::new(Vec::new()),
            hooks: Mutex::new(Vec::new()),
            counter: Mutex::new(0),
        }
    }
}

impl FakeRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Réponse pour toute commande dont la ligne commence par `prefix` (dernière règle prioritaire).
    pub fn on(&self, prefix: &str, out: CmdOutput) -> &Self {
        self.rules.lock().unwrap().push((prefix.to_string(), out));
        self
    }

    /// Réponse calculée (prioritaire sur les règles).
    pub fn hook(&self, f: impl Fn(&Cmd) -> Option<CmdOutput> + Send + Sync + 'static) -> &Self {
        self.hooks.lock().unwrap().push(Box::new(f));
        self
    }

    /// Simule `prlimit … apt-helper download-file <url> <dest> SHA256:<x>` : écrit le contenu
    /// associé à l'URL dans `dest` (comme apt-helper, sans vérifier l'empreinte : le broker
    /// doit la revérifier), ou échoue comme une 404. Les URL servies sont notées dans `fetched`.
    pub fn serve_downloads(&self, files: HashMap<String, Vec<u8>>) -> std::sync::Arc<Mutex<Vec<String>>> {
        let fetched = std::sync::Arc::new(Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&fetched);
        self.hook(move |cmd| {
            if cmd.program != bin::PRLIMIT {
                return None;
            }
            let i = cmd.args.iter().position(|a| a == "download-file")?;
            let (url, dest) = (&cmd.args[i + 1], &cmd.args[i + 2]);
            log.lock().unwrap().push(url.clone());
            Some(match files.get(url) {
                Some(data) => {
                    std::fs::write(dest, data).unwrap();
                    CmdOutput::ok(format!("Get:1 {url}\n"))
                }
                None => CmdOutput::fail(100, format!("E: Failed to fetch {url}  404  Not Found\nE: Download Failed\n")),
            })
        });
        fetched
    }

    pub fn lines(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(Recorded::line).collect()
    }

    pub fn ran(&self, prefix: &str) -> bool {
        self.lines().iter().any(|l| l.starts_with(prefix))
    }

    pub fn count(&self, prefix: &str) -> usize {
        self.lines().iter().filter(|l| l.starts_with(prefix)).count()
    }
}

impl CommandRunner for FakeRunner {
    fn run(&self, cmd: &Cmd) -> io::Result<CmdOutput> {
        assert!(cmd.program.starts_with('/'), "binaire non absolu : {}", cmd.program);
        let rec = Recorded { program: cmd.program.into(), args: cmd.args.clone(), had_stdin: cmd.stdin.is_some() };
        let line = rec.line();
        self.calls.lock().unwrap().push(rec);
        for h in self.hooks.lock().unwrap().iter().rev() {
            if let Some(out) = h(cmd) {
                return Ok(out);
            }
        }
        if let Some((_, out)) = self.rules.lock().unwrap().iter().rev().find(|(p, _)| line.starts_with(p.as_str())) {
            return Ok(out.clone());
        }
        if cmd.program == bin::WG && cmd.args == ["genkey"] {
            let mut c = self.counter.lock().unwrap();
            *c += 1;
            return Ok(CmdOutput::ok(format!("{}\n", fake_key(*c))));
        }
        if cmd.program == bin::WG && cmd.args == ["pubkey"] {
            let input = String::from_utf8_lossy(cmd.stdin.as_deref().unwrap_or_default()).to_string();
            return Ok(CmdOutput::ok(format!("{}\n", fake_pub(&input))));
        }
        Ok(CmdOutput::ok(""))
    }
}
