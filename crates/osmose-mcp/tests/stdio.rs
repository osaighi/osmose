//! Tests d'intégration : le binaire `osmose-mcp` est lancé comme le ferait Claude Code
//! (JSON-RPC ligne à ligne sur stdin/stdout), sans terminal de contrôle.
//!
//! 1. Sans osmosed : `initialize`, `tools/list` (= catalogue du contrat) et chemins de refus.
//! 2. Avec un faux osmosed sur un `dbus-daemon` privé (servi à la signature du contrat) :
//!    confirmation, jeton, refus de l'utilisateur et filtrage de `user_only`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use osmose_proto::broker::ActionResult;
use osmose_proto::dbus::{ASSISTANT_BUS_NAME, ASSISTANT_PATH};
use osmose_proto::tools::{ToolInvocation, catalog};
use serde_json::{Value, json};

const NO_BUS: &str = "unix:path=/nonexistent/osmose-mcp-test/bus";

struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl Mcp {
    fn spawn(session_bus: &str) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_osmose-mcp"));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("DBUS_SESSION_BUS_ADDRESS", session_bus)
            .env("DBUS_SYSTEM_BUS_ADDRESS", NO_BUS)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        // Tests d'une autre architecture sous qemu-user (binfmt_misc) : la racine des
        // bibliothèques de la cible est la seule variable transmise en plus.
        if let Some(prefix) = std::env::var_os("QEMU_LD_PREFIX") {
            cmd.env("QEMU_LD_PREFIX", prefix);
        }
        // Nouvelle session : pas de terminal de contrôle, donc pas de repli sur /dev/tty.
        // SAFETY : setsid() est async-signal-safe et n'alloue pas.
        unsafe {
            cmd.pre_exec(|| nix::unistd::setsid().map(|_| ()).map_err(std::io::Error::from));
        }
        let mut child = cmd.spawn().expect("lancement d'osmose-mcp");
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stdin = child.stdin.take();
        Self { child, stdin, lines }
    }

    fn send(&mut self, msg: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    }

    fn recv(&self) -> Value {
        let line = self.lines.recv_timeout(Duration::from_secs(30)).expect("réponse d'osmose-mcp");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("stdout non JSON ({e}) : {line}"))
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let resp = self.recv();
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], id, "{resp}");
        resp
    }

    fn initialize(&mut self) -> Value {
        let resp = self.request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "osmose-test", "version": "0" }
            }),
        );
        self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        resp
    }

    fn call(&mut self, id: u64, name: &str, args: Value) -> (bool, String) {
        let resp = self.request(id, "tools/call", json!({ "name": name, "arguments": args }));
        let result = &resp["result"];
        assert!(result.is_object(), "{resp}");
        let text = result["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                assert_eq!(c["type"], "text");
                c["text"].as_str().unwrap().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        (result["isError"].as_bool().unwrap_or(false), text)
    }

    /// Ferme stdin et vérifie une sortie propre.
    fn finish(mut self) {
        drop(self.stdin.take());
        for _ in 0..100 {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "statut de sortie : {status}");
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        panic!("osmose-mcp ne s'est pas arrêté à la fermeture de stdin");
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn initialize_list_tools_and_refusals_without_osmosed() {
    let mut mcp = Mcp::spawn(NO_BUS);
    let init = mcp.initialize();
    let r = &init["result"];
    assert_eq!(r["serverInfo"]["name"], "osmose", "{init}");
    assert_eq!(r["protocolVersion"], "2025-06-18");
    assert!(r["capabilities"]["tools"].is_object(), "{init}");
    assert!(r["instructions"].as_str().unwrap().contains("declined"));

    let list = mcp.request(2, "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().expect("tools").clone();
    let specs = catalog();
    assert_eq!(tools.len(), specs.len());
    for (t, s) in tools.iter().zip(&specs) {
        assert_eq!(t["name"], s.name);
        assert_eq!(t["description"], s.description);
        assert_eq!(t["inputSchema"], s.input_schema);
    }

    // Action système modifiante, ni osmosed ni terminal : refus, rien n'est exécuté.
    let (is_err, text) = mcp.call(3, "install_packages", json!({ "packages": ["gimp"] }));
    assert!(is_err);
    assert!(text.starts_with("Confirmation impossible"), "{text}");

    // Action locale sans osmosed : refus explicite.
    let (is_err, text) = mcp.call(4, "system_info", json!({}));
    assert!(is_err);
    assert!(text.contains("osmosed"), "{text}");

    // Lecture seule : passe directement au broker, injoignable ici.
    let (is_err, text) = mcp.call(5, "failed_units", json!({}));
    assert!(is_err);
    assert!(text.contains("osmose-broker"), "{text}");

    // Appels invalides.
    let (is_err, text) = mcp.call(6, "format_disk", json!({}));
    assert!(is_err);
    assert!(text.starts_with("Appel refusé"), "{text}");
    let (is_err, text) = mcp.call(7, "install_packages", json!({ "packages": ["$(reboot)"] }));
    assert!(is_err);
    assert!(text.starts_with("Appel refusé"), "{text}");

    mcp.finish();
}

// ---------------------------------------------------------------------------------------
// Faux osmosed sur un bus privé.

struct PrivateBus {
    child: Child,
    address: String,
    dir: PathBuf,
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn start_bus() -> Option<PrivateBus> {
    let exe = Path::new("/usr/bin/dbus-daemon");
    if !exe.exists() {
        return None;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("osmose-mcp-bus-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let mut child = Command::new(exe)
        .args([
            "--session".to_string(),
            "--nofork".into(),
            "--nopidfile".into(),
            "--print-address=1".into(),
            format!("--address=unix:path={}", dir.join("bus").display()),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut line = String::new();
    BufReader::new(child.stdout.take()?).read_line(&mut line).ok()?;
    let address = line.trim().to_string();
    if address.is_empty() {
        let _ = child.kill();
        return None;
    }
    Some(PrivateBus { child, address, dir })
}

#[derive(Default)]
struct Calls {
    confirmations: Vec<(String, ToolInvocation)>,
    executions: Vec<(ToolInvocation, String)>,
}

struct FakeOsmosed {
    calls: Arc<Mutex<Calls>>,
}

#[zbus::interface(name = "org.osmose.Assistant1")]
impl FakeOsmosed {
    async fn request_confirmation(&self, tool: &str, invocation_json: &str) -> String {
        let inv: ToolInvocation = serde_json::from_str(invocation_json).expect("invocation valide");
        self.calls.lock().unwrap().confirmations.push((tool.to_string(), inv));
        // L'utilisateur refuse les désinstallations, accepte le reste.
        if tool == "remove_packages" { String::new() } else { format!("jeton-{tool}") }
    }

    async fn execute_tool(&self, invocation_json: &str, token: &str) -> String {
        let inv: ToolInvocation = serde_json::from_str(invocation_json).expect("invocation valide");
        self.calls.lock().unwrap().executions.push((inv.clone(), token.to_string()));
        let mut r = ActionResult::ok("Fait.");
        if let ToolInvocation::Broker(osmose_proto::broker::BrokerAction::RemoteAddDevice { name }) = inv {
            r = ActionResult::ok(format!("Appareil « {name} » ajouté."));
            r.data = Some(json!({ "name": name, "ip": "10.77.0.2" }));
            r.user_only = Some(json!({
                "filename": format!("osmose-{name}.conf"),
                "config": "[Interface]\nPrivateKey = TOPSECRETTOPSECRETTOPSECRETTOPSECRETTOPSEC=\n",
                "qr_utf8": "QR",
                "qr_svg": "<svg/>"
            }));
        }
        serde_json::to_string(&r).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tools_call_through_osmosed_over_dbus() {
    let Some(bus) = start_bus() else {
        eprintln!("dbus-daemon absent : test ignoré");
        return;
    };
    let calls = Arc::new(Mutex::new(Calls::default()));
    let _conn = zbus::connection::Builder::address(bus.address.as_str())
        .name(ASSISTANT_BUS_NAME)
        .serve_at(ASSISTANT_PATH, FakeOsmosed { calls: Arc::clone(&calls) })
        .build()
        .await
        .expect("faux osmosed");

    let address = bus.address.clone();
    let calls2 = Arc::clone(&calls);
    tokio::task::spawn_blocking(move || {
        let mut mcp = Mcp::spawn(&address);
        mcp.initialize();

        let (is_err, text) = mcp.call(2, "remote_add_device", json!({ "name": "tel" }));
        assert!(!is_err, "{text}");
        assert!(text.contains("10.77.0.2"), "{text}");
        for secret in ["TOPSECRET", "PrivateKey", "svg", "user_only", "osmose-tel.conf"] {
            assert!(!text.contains(secret), "{secret} transmis au modèle : {text}");
        }

        let (is_err, text) = mcp.call(3, "remove_packages", json!({ "packages": ["gimp"] }));
        assert!(!is_err, "un refus de l'utilisateur n'est pas une erreur d'outil");
        assert!(text.contains("L'utilisateur a refusé"), "{text}");

        let (is_err, text) = mcp.call(4, "failed_units", json!({}));
        assert!(!is_err, "{text}");
        assert!(text.contains("Fait."));
        mcp.finish();

        let c = calls2.lock().unwrap();
        let tools: Vec<&str> = c.confirmations.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(tools, ["remote_add_device", "remove_packages"], "pas de confirmation en lecture seule");
        assert_eq!(c.executions.len(), 2, "le refus n'est jamais exécuté");
        assert_eq!(c.executions[0].1, "jeton-remote_add_device");
        assert_eq!(c.executions[0].0, c.confirmations[0].1, "même invocation confirmée et exécutée");
        assert_eq!(c.executions[1].1, "");
    })
    .await
    .unwrap();
}
