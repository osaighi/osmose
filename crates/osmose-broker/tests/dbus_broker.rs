//! Test d'intégration D-Bus : le broker est servi sur un `dbus-daemon` privé, avec un faux
//! service polkit (même signature que `org.freedesktop.PolicyKit1.Authority`) et un faux
//! exécuteur de commandes. Il est appelé par `osmose_proto::dbus::BrokerProxy`, ce qui
//! prouve que les signatures du serveur et du proxy du contrat correspondent.
//!
//! Le chemin polkit du broker est le **vrai** (aucun mode de test ne le contourne).

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use osmose_broker::config::Config;
use osmose_broker::runner::{Cmd, CmdOutput, CommandRunner};
use osmose_broker::service::Broker;
use osmose_proto::broker::ActionResult;
use osmose_proto::dbus::{BROKER_BUS_NAME, BROKER_PATH, BrokerProxy};
use serde::{Deserialize, Serialize};
use zbus::OwnedVariant;

struct PrivateBus {
    child: Child,
    address: String,
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_bus(dir: &Path) -> Option<PrivateBus> {
    let exe = Path::new("/usr/bin/dbus-daemon");
    if !exe.exists() {
        return None;
    }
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
    Some(PrivateBus { child, address })
}

/// Appel reçu par le faux polkit : (type de sujet, nom, action, drapeaux, id d'annulation).
type PolkitCall = (String, String, String, u32, String);

#[derive(Debug, Serialize, Deserialize, zbus::Type)]
struct AuthResult {
    is_authorized: bool,
    is_challenge: bool,
    details: HashMap<String, String>,
}

struct FakePolkit {
    allowed: Vec<&'static str>,
    challenge: Vec<&'static str>,
    calls: Arc<Mutex<Vec<PolkitCall>>>,
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.Authority")]
impl FakePolkit {
    fn check_authorization(
        &self,
        subject: (String, HashMap<String, OwnedVariant>),
        action_id: String,
        _details: HashMap<String, String>,
        flags: u32,
        cancellation_id: String,
    ) -> AuthResult {
        let name = subject.1.get("name").and_then(|v| <&str>::try_from(v).ok()).unwrap_or("").to_string();
        let authorized = self.allowed.contains(&action_id.as_str());
        let challenge = self.challenge.contains(&action_id.as_str());
        self.calls.lock().unwrap().push((subject.0, name, action_id, flags, cancellation_id));
        AuthResult { is_authorized: authorized, is_challenge: challenge, details: HashMap::new() }
    }
}

#[derive(Default)]
struct RecRunner {
    lines: Mutex<Vec<String>>,
    keys: Mutex<u8>,
}

fn key(seed: u8) -> String {
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s: String = (0..43).map(|i| alphabet[(seed as usize * 11 + i * 5) % 64] as char).collect();
    s.push('=');
    s
}

impl CommandRunner for RecRunner {
    fn run(&self, cmd: &Cmd) -> std::io::Result<CmdOutput> {
        self.lines.lock().unwrap().push(cmd.display());
        Ok(match (cmd.program, cmd.args.first().map(String::as_str)) {
            ("/usr/bin/wg", Some("genkey")) => {
                let mut k = self.keys.lock().unwrap();
                *k += 1;
                CmdOutput::ok(format!("{}\n", key(*k)))
            }
            ("/usr/bin/wg", Some("pubkey")) => {
                let input = String::from_utf8_lossy(cmd.stdin.as_deref().unwrap_or_default()).trim().to_string();
                let seed = input.bytes().fold(0u8, |a, b| a.wrapping_add(b)) | 0x80;
                CmdOutput::ok(format!("{}\n", key(seed)))
            }
            ("/usr/bin/systemctl", Some("--failed")) => {
                CmdOutput::ok("xrdp.service loaded failed failed xrdp daemon\n")
            }
            _ => CmdOutput::ok(""),
        })
    }
}

/// Sonde « peut lire le journal » du test : réponse programmable, uid reçu mémorisé.
static JOURNAL_OK: AtomicBool = AtomicBool::new(false);
static JOURNAL_UID: AtomicU32 = AtomicU32::new(u32::MAX);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn broker_interface_matches_the_contract_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let Some(bus) = start_bus(dir.path()) else {
        eprintln!("dbus-daemon indisponible : test ignoré");
        return;
    };

    // Faux polkit.
    let calls = Arc::new(Mutex::new(Vec::new()));
    let polkit = FakePolkit {
        allowed: vec!["org.osmose.broker.read", "org.osmose.broker.remote"],
        challenge: vec!["org.osmose.broker.system"],
        calls: Arc::clone(&calls),
    };
    let _polkit_conn = zbus::connection::Builder::address(bus.address.as_str())
        .name("org.freedesktop.PolicyKit1")
        .serve_at("/org/freedesktop/PolicyKit1/Authority", polkit)
        .build()
        .await
        .unwrap();

    // Broker (exécuteur et chemins de test, polkit réel via D-Bus).
    let root = dir.path().join("root");
    let mut cfg = Config::under(&root);
    cfg.primary_ipv4 = || Some(Ipv4Addr::new(198, 51, 100, 20));
    cfg.journal_reader = |uid| {
        JOURNAL_UID.store(uid, Ordering::SeqCst);
        JOURNAL_OK.load(Ordering::SeqCst)
    };
    let runner = Arc::new(RecRunner::default());
    let broker = Broker::new(cfg.clone(), runner.clone());
    let _broker_conn = zbus::connection::Builder::address(bus.address.as_str())
        .name(BROKER_BUS_NAME)
        .serve_at(BROKER_PATH, broker)
        .build()
        .await
        .unwrap();

    // Client : proxy du contrat.
    let client = zbus::connection::Builder::address(bus.address.as_str()).build().await.unwrap();
    let me = client.unique_name().unwrap().to_string();
    let proxy = BrokerProxy::new(&client).await.unwrap();
    let call = |json: &'static str| {
        let proxy = proxy.clone();
        async move {
            let raw = proxy.execute(json).await.expect("appel D-Bus Execute");
            serde_json::from_str::<ActionResult>(&raw).expect("JSON d'ActionResult")
        }
    };

    // Propriété Version.
    assert_eq!(
        proxy.version().await.unwrap(),
        format!("{}/{}", env!("CARGO_PKG_VERSION"), osmose_proto::CONTRACT_VERSION)
    );

    // Describe : validation sans polkit ni exécution.
    let raw = proxy.describe(r#"{"action":"packages_install","packages":["gimp"]}"#).await.unwrap();
    let d: ActionResult = serde_json::from_str(&raw).unwrap();
    assert!(d.ok);
    assert_eq!(d.message, "Installer : gimp");
    assert_eq!(d.data.unwrap()["polkit_action"], "org.osmose.broker.packages");
    let raw = proxy.describe(r#"{"action":"packages_install","packages":["$(reboot)"]}"#).await.unwrap();
    assert!(!serde_json::from_str::<ActionResult>(&raw).unwrap().ok);
    assert!(calls.lock().unwrap().is_empty());

    // Action de lecture autorisée : polkit interrogé avec le nom unique de l'appelant.
    let r = call(r#"{"action":"failed_units"}"#).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.message, "1 service(s) en échec : xrdp.service.");
    {
        let c = calls.lock().unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(
            c[0],
            ("system-bus-name".to_string(), me.clone(), "org.osmose.broker.read".to_string(), 0, String::new())
        );
    }
    assert_eq!(runner.lines.lock().unwrap().as_slice(), ["/usr/bin/systemctl --failed --plain --no-legend --no-pager"]);

    // Action modifiante refusée par polkit : rien n'est exécuté.
    let r = call(r#"{"action":"packages_install","packages":["gimp"]}"#).await;
    assert!(!r.ok);
    assert!(r.message.contains("osmose-admin"), "{}", r.message);
    // Demande d'authentification interactive = refus.
    let r = call(r#"{"action":"set_timezone","timezone":"Europe/Paris"}"#).await;
    assert!(!r.ok);
    assert_eq!(runner.lines.lock().unwrap().len(), 1);
    assert_eq!(calls.lock().unwrap().len(), 3);

    // JSON invalide, champ inconnu, valeur invalide, WineFixApply : refusés avant polkit.
    for bad in [
        "pas du json",
        r#"{"action":"failed_units","extra":true}"#,
        r#"{"action":"journal_tail","unit":null,"priority":9,"lines":10}"#,
        r#"{"action":"wine_fix_apply","app_id":"notepad","fix":{"kind":"virtual_desktop","enabled":true}}"#,
    ] {
        let r = call(bad).await;
        assert!(!r.ok, "{bad}");
    }
    assert_eq!(calls.lock().unwrap().len(), 3);

    // Ajout d'appareil autorisé : config client dans user_only, jamais dans les données modèle.
    let r = call(r#"{"action":"remote_add_device","name":"laptop"}"#).await;
    assert!(r.ok, "{r:?}");
    let uo = r.user_only.clone().unwrap();
    let conf = uo["config"].as_str().unwrap();
    assert!(conf.contains("Endpoint = 198.51.100.20:51820"));
    let client_private = conf.lines().find_map(|l| l.strip_prefix("PrivateKey = ")).unwrap();
    assert!(!r.for_model().to_string().contains(client_private));
    assert!(!std::fs::read_to_string(cfg.devices_file()).unwrap().contains(client_private));
    assert_eq!(calls.lock().unwrap().last().unwrap().2, "org.osmose.broker.remote");

    let r = call(r#"{"action":"remote_list_devices"}"#).await;
    assert!(r.ok);
    assert_eq!(r.data.unwrap()["devices"][0]["name"], "laptop");

    // Journal : polkit « read » ne suffit pas, l'appelant (son uid réel, fourni par le bus)
    // doit pouvoir lire lui-même le journal système.
    let journal = r#"{"action":"journal_tail","unit":null,"priority":null,"lines":5}"#;
    let before = runner.lines.lock().unwrap().len();
    let r = call(journal).await;
    assert!(!r.ok);
    assert!(r.message.contains("réservée aux administrateurs"), "{}", r.message);
    assert_eq!(JOURNAL_UID.load(Ordering::SeqCst), nix::unistd::getuid().as_raw());
    assert_eq!(calls.lock().unwrap().last().unwrap().2, "org.osmose.broker.read");
    assert_eq!(runner.lines.lock().unwrap().len(), before, "journalctl non lancé");
    JOURNAL_OK.store(true, Ordering::SeqCst);
    let r = call(journal).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        runner.lines.lock().unwrap().last().unwrap(),
        "/usr/bin/journalctl --no-pager --system -o short-iso --lines=5"
    );

    drop(bus);
}
