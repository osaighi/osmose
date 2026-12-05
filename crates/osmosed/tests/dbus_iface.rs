//! Test d'intégration D-Bus : un bus de session privé (`dbus-daemon`), le serveur d'osmosed
//! avec un fournisseur factice, et le proxy du contrat (`osmose_proto::dbus::AssistantProxy`).
//! Chaque méthode et chaque signal du proxy est exercé : un nom ou une signature divergente
//! ferait échouer l'appel ou la réception.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use osmose_ai::types::{Block, Message, Role, StopKind, TurnEvent, TurnOutcome, TurnRequest};
use osmose_ai::{AiError, Provider};
use osmose_proto::assistant::{AiSettings, LinkStatus, LoginChallenge, ProviderKind, ToolProposal};
use osmose_proto::broker::ActionResult;
use osmose_proto::dbus::{ASSISTANT_BUS_NAME, ASSISTANT_PATH, AssistantProxy};
use osmose_proto::profile::{Profile, Theme};
use osmose_proto::tools::parse_tool_call;
use osmosed::broker::BrokerClient;
use osmosed::config::Config;
use osmosed::core::Core;
use osmosed::dbus::{ServeError, serve};
use osmosed::events;
use osmosed::providers::ProviderFactory;
use serde_json::json;
use tokio::sync::{mpsc, watch};

// ---------------------------------------------------------------- bus privé

struct Bus {
    child: Child,
    address: String,
    _dir: tempfile::TempDir,
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const BUS_CONFIG: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir=@DIR@</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#;

fn start_bus() -> Option<Bus> {
    let daemon = ["/usr/bin/dbus-daemon", "/bin/dbus-daemon"].into_iter().find(|p| Path::new(p).exists());
    let Some(daemon) = daemon else {
        eprintln!("dbus-daemon absent : test D-Bus ignoré (installer le paquet « dbus »)");
        return None;
    };
    let dir = tempfile::tempdir().unwrap();
    let conf = dir.path().join("bus.conf");
    std::fs::write(&conf, BUS_CONFIG.replace("@DIR@", &dir.path().display().to_string())).unwrap();
    let mut child = Command::new(daemon)
        .arg(format!("--config-file={}", conf.display()))
        .arg("--nofork")
        .arg("--print-address")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("dbus-daemon");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let address = line.trim().to_string();
    assert!(address.starts_with("unix:"), "adresse : {address:?}");
    Some(Bus { child, address, _dir: dir })
}

async fn connect(bus: &Bus) -> zbus::Connection {
    zbus::connection::Builder::address(bus.address.as_str()).build().await.unwrap()
}

// ---------------------------------------------------------------- doubles

struct Fake {
    kind: ProviderKind,
    status: watch::Sender<LinkStatus>,
    script: Mutex<VecDeque<Message>>,
    /// Appels à `status` (pour Claude Code, chacun lance `claude auth status`).
    status_calls: AtomicUsize,
}

impl Fake {
    fn new(kind: ProviderKind, linked: bool) -> Arc<Self> {
        Arc::new(Self {
            kind,
            status: watch::channel(LinkStatus { linked, provider: Some(kind), ..LinkStatus::default() }).0,
            script: Mutex::new(VecDeque::new()),
            status_calls: AtomicUsize::new(0),
        })
    }
}

struct Shared(Arc<Fake>);

#[async_trait]
impl Provider for Shared {
    fn kind(&self) -> ProviderKind {
        self.0.kind
    }
    async fn status(&self) -> LinkStatus {
        self.0.status_calls.fetch_add(1, Ordering::SeqCst);
        self.0.status.borrow().clone()
    }
    fn status_watch(&self) -> watch::Receiver<LinkStatus> {
        self.0.status.subscribe()
    }
    async fn start_login(&self) -> Result<LoginChallenge, AiError> {
        if self.0.kind == ProviderKind::ClaudeSubscription {
            // Connexion qui se termine dans un terminal : osmosed vérifie le statut à intervalles.
            return Ok(LoginChallenge {
                provider: Some(self.0.kind),
                terminal_command: Some(vec!["/usr/bin/true".into(), "auth".into(), "login".into()]),
                instructions_fr: "Connectez-vous dans le terminal.".into(),
                ..LoginChallenge::default()
            });
        }
        Ok(LoginChallenge {
            provider: Some(self.0.kind),
            authorize_url: Some("https://auth.example.org/a".into()),
            callback_port: Some(1455),
            accepts_callback_paste: true,
            terminal_command: None,
            instructions_fr: "Ouvrez l'adresse.".into(),
        })
    }
    async fn complete_login(&self, input: &str) -> Result<LinkStatus, AiError> {
        if input != "bonne-cle" {
            return Err(AiError::LoginFailed("clé refusée".into()));
        }
        let kind = self.0.kind;
        self.0.status.send_replace(LinkStatus { linked: true, provider: Some(kind), ..LinkStatus::default() });
        Ok(self.0.status.borrow().clone())
    }
    async fn logout(&self) -> Result<LinkStatus, AiError> {
        let kind = self.0.kind;
        self.0.status.send_replace(LinkStatus { linked: false, provider: Some(kind), ..LinkStatus::default() });
        Ok(self.0.status.borrow().clone())
    }
    async fn turn(
        &self,
        _req: &TurnRequest,
        events: &mpsc::UnboundedSender<TurnEvent>,
    ) -> Result<TurnOutcome, AiError> {
        let msg = self.0.script.lock().unwrap().pop_front().unwrap_or_else(|| Message {
            role: Role::Assistant,
            blocks: vec![Block::Text { text: "Bonjour !".into() }],
        });
        if msg.text() == "__bloque__" {
            std::future::pending::<()>().await;
        }
        let t = msg.text();
        if !t.is_empty() {
            let _ = events.send(TurnEvent::TextDelta(t[..3].to_string()));
            let _ = events.send(TurnEvent::TextDelta(t[3..].to_string()));
        }
        let stop = if msg.tool_calls().is_empty() { StopKind::EndTurn } else { StopKind::ToolUse };
        Ok(TurnOutcome { message: msg, stop, usage: None })
    }
}

#[derive(Default)]
struct Broker {
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl BrokerClient for Broker {
    async fn execute(&self, action_json: &str) -> Result<String, String> {
        self.calls.lock().unwrap().push(action_json.to_string());
        let mut r = ActionResult::ok("Fait.");
        if action_json.contains("remote_add_device") {
            r.user_only = Some(json!({"config": "[Interface]\nPrivateKey = SECRET", "qr_utf8": "▀▄"}));
        }
        Ok(serde_json::to_string(&r).unwrap())
    }
}

struct Server {
    core: Arc<Core>,
    _conn: zbus::Connection,
    _dir: tempfile::TempDir,
    fakes: HashMap<ProviderKind, Arc<Fake>>,
    broker: Arc<Broker>,
}

async fn start_server(bus: &Bus) -> Result<Server, ServeError> {
    let dir = tempfile::tempdir().unwrap();
    let fakes: HashMap<ProviderKind, Arc<Fake>> =
        ProviderKind::ALL.into_iter().map(|k| (k, Fake::new(k, k == ProviderKind::Chatgpt))).collect();
    let map = fakes.clone();
    let factory: ProviderFactory =
        Arc::new(move |k: ProviderKind, _: &AiSettings| -> Box<dyn Provider> { Box::new(Shared(map[&k].clone())) });
    let broker = Arc::new(Broker::default());
    let (tx, rx) = events::channel();
    let core = Core::new(Config::under(dir.path()), tx, factory, broker.clone());
    let conn = connect(bus).await;
    serve(&conn, core.clone(), rx).await?;
    Ok(Server { core, _conn: conn, _dir: dir, fakes, broker })
}

async fn next<S: futures::Stream + Unpin>(s: &mut S) -> S::Item {
    tokio::time::timeout(Duration::from_secs(10), s.next()).await.expect("signal attendu").expect("flux")
}

fn method_error_name(e: &zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, _, _) => name.to_string(),
        zbus::Error::FDO(f) => zbus::DBusError::name(&**f).to_string(),
        other => format!("{other:?}"),
    }
}

// ---------------------------------------------------------------- tests

#[tokio::test]
async fn interface_matches_the_contract_proxy() {
    let Some(bus) = start_bus() else { return };
    let server = start_server(&bus).await.unwrap();
    let client = connect(&bus).await;
    let proxy = AssistantProxy::new(&client).await.unwrap();

    // Introspection : tous les membres du contrat, avec leurs signatures.
    let xml = zbus::fdo::IntrospectableProxy::builder(&client)
        .destination(ASSISTANT_BUS_NAME)
        .path(ASSISTANT_PATH)
        .build()
        .await
        .unwrap()
        .introspect()
        .await
        .unwrap();
    for m in [
        "LinkStatus",
        "StartLogin",
        "CompleteLogin",
        "Logout",
        "SetActiveProvider",
        "Ask",
        "Confirm",
        "Cancel",
        "ResetConversation",
        "RequestConfirmation",
        "ExecuteTool",
        "GetProfile",
        "SetProfile",
    ] {
        assert!(xml.contains(&format!("<method name=\"{m}\">")), "méthode {m} absente :\n{xml}");
    }
    for s in ["Delta", "ToolProposal", "ToolActivity", "UserOnly", "Done", "Failed", "LinkChanged"] {
        assert!(xml.contains(&format!("<signal name=\"{s}\">")), "signal {s} absent");
    }

    let mut deltas = proxy.receive_delta().await.unwrap();
    let mut dones = proxy.receive_done().await.unwrap();
    let mut proposals = proxy.receive_tool_proposal().await.unwrap();
    let mut activities = proxy.receive_tool_activity().await.unwrap();
    let mut user_only = proxy.receive_user_only().await.unwrap();
    let mut failures = proxy.receive_failed().await.unwrap();
    let mut links = proxy.receive_link_changed().await.unwrap();

    // LinkStatus
    let st: LinkStatus = serde_json::from_str(&proxy.link_status().await.unwrap()).unwrap();
    assert!(st.linked);
    assert_eq!(st.provider, Some(ProviderKind::Chatgpt));

    // Ask → Delta… → Done
    let rid = proxy.ask("t", "Bonjour", "shell").await.unwrap();
    let mut text = String::new();
    for _ in 0..2 {
        let d = next(&mut deltas).await;
        let a = d.args().unwrap();
        assert_eq!(a.request_id(), &rid);
        text.push_str(a.text());
    }
    assert_eq!(text, "Bonjour !");
    let d = next(&mut dones).await;
    assert_eq!(d.args().unwrap().request_id(), &rid);
    assert_eq!(*d.args().unwrap().final_text(), "Bonjour !");

    // ToolProposal → Confirm → ToolActivity, UserOnly, Done
    server.fakes[&ProviderKind::Chatgpt].script.lock().unwrap().extend([
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "c1".into(),
                name: "remote_add_device".into(),
                arguments: json!({"name": "laptop"}),
            }],
        },
        Message { role: Role::Assistant, blocks: vec![Block::Text { text: "C'est fait.".into() }] },
    ]);
    let rid = proxy.ask("t", "Ajoute mon portable", "shell").await.unwrap();
    let p = next(&mut proposals).await;
    assert_eq!(p.args().unwrap().request_id(), &rid);
    let prop: ToolProposal = serde_json::from_str(p.args().unwrap().proposal_json()).unwrap();
    assert_eq!(prop.tool, "remote_add_device");
    proxy.confirm(&rid, &prop.proposal_id, true).await.unwrap();
    let a1 = next(&mut activities).await;
    assert!(a1.args().unwrap().summary().starts_with("En cours"));
    let u = next(&mut user_only).await;
    assert_eq!(u.args().unwrap().request_id(), &rid);
    assert!(u.args().unwrap().payload_json().contains("SECRET"));
    let d = next(&mut dones).await;
    assert_eq!(*d.args().unwrap().final_text(), "C'est fait.");
    assert!(!format!("{:?}", server.core.history("t")).contains("SECRET"));
    // Deuxième réponse à la même proposition : erreur D-Bus.
    let e = proxy.confirm(&rid, &prop.proposal_id, true).await.unwrap_err();
    assert_eq!(method_error_name(&e), "org.freedesktop.DBus.Error.Failed");

    // Cancel → Failed
    server.fakes[&ProviderKind::Chatgpt]
        .script
        .lock()
        .unwrap()
        .push_back(Message { role: Role::Assistant, blocks: vec![Block::Text { text: "__bloque__".into() }] });
    let rid = proxy.ask("u", "Attends", "cli").await.unwrap();
    proxy.cancel(&rid).await.unwrap();
    let f = next(&mut failures).await;
    assert_eq!(f.args().unwrap().request_id(), &rid);
    assert_eq!(*f.args().unwrap().message(), "Demande annulée.");

    // ResetConversation et erreurs d'arguments.
    proxy.reset_conversation("t").await.unwrap();
    assert!(server.core.history("t").is_empty());
    let e = proxy.reset_conversation("../x").await.unwrap_err();
    assert_eq!(method_error_name(&e), "org.freedesktop.DBus.Error.InvalidArgs");
    let e = proxy.ask("t", "x", "navigateur").await.unwrap_err();
    assert_eq!(method_error_name(&e), "org.freedesktop.DBus.Error.InvalidArgs");

    // StartLogin / CompleteLogin / LinkChanged / SetActiveProvider / Logout
    let ch: LoginChallenge = serde_json::from_str(&proxy.start_login("openai_api_key").await.unwrap()).unwrap();
    assert_eq!(ch.callback_port, Some(1455));
    let e = proxy.complete_login("openai_api_key", "mauvaise").await.unwrap_err();
    assert_eq!(method_error_name(&e), "org.freedesktop.DBus.Error.Failed");
    let st: LinkStatus =
        serde_json::from_str(&proxy.complete_login("openai_api_key", "bonne-cle").await.unwrap()).unwrap();
    assert!(st.linked);
    let l = next(&mut links).await;
    let st: LinkStatus = serde_json::from_str(l.args().unwrap().status_json()).unwrap();
    assert!(st.linked);
    let st: LinkStatus = serde_json::from_str(&proxy.set_active_provider("openai_api_key").await.unwrap()).unwrap();
    assert_eq!(st.provider, Some(ProviderKind::OpenaiApiKey));
    let _ = next(&mut links).await;
    let st: LinkStatus = serde_json::from_str(&proxy.logout("openai_api_key").await.unwrap()).unwrap();
    assert!(!st.linked);
    let l = next(&mut links).await;
    let st: LinkStatus = serde_json::from_str(l.args().unwrap().status_json()).unwrap();
    assert_eq!(st.provider, Some(ProviderKind::Chatgpt), "repli sur le compte encore lié");
    let e = proxy.start_login("inconnu").await.unwrap_err();
    assert_eq!(method_error_name(&e), "org.freedesktop.DBus.Error.InvalidArgs");

    // RequestConfirmation (autre connexion, comme osmose-mcp) → Confirm (interface) → ExecuteTool
    let mcp_conn = connect(&bus).await;
    let mcp = AssistantProxy::new(&mcp_conn).await.unwrap();
    let inv =
        serde_json::to_string(&parse_tool_call("install_packages", &json!({"packages": ["gimp"]})).unwrap()).unwrap();
    let mcp2 = mcp.clone();
    let inv2 = inv.clone();
    let pending = tokio::spawn(async move { mcp2.request_confirmation("install_packages", &inv2).await });
    let p = next(&mut proposals).await;
    let prop: ToolProposal = serde_json::from_str(p.args().unwrap().proposal_json()).unwrap();
    assert_eq!(prop.origin, osmose_proto::assistant::ProposalOrigin::External);
    // osmose-mcp ne peut pas approuver sa propre demande.
    assert!(mcp.confirm(&prop.request_id, &prop.proposal_id, true).await.is_err());
    proxy.confirm(&prop.request_id, &prop.proposal_id, true).await.unwrap();
    let token = pending.await.unwrap().unwrap();
    assert_eq!(token.len(), 64);
    let r: ActionResult = serde_json::from_str(&mcp.execute_tool(&inv, &token).await.unwrap()).unwrap();
    assert!(r.ok, "{}", r.message);
    let r: ActionResult = serde_json::from_str(&mcp.execute_tool(&inv, &token).await.unwrap()).unwrap();
    assert!(!r.ok, "jeton à usage unique");
    let calls = server.broker.calls.lock().unwrap().clone();
    assert_eq!(calls.iter().filter(|c| c.contains("packages_install")).count(), 1);

    // GetProfile / SetProfile
    let mut prof: Profile = serde_json::from_str(&proxy.get_profile().await.unwrap()).unwrap();
    assert_eq!(prof, Profile::default());
    prof.theme = Theme::Dark;
    prof.onboarded = true;
    proxy.set_profile(&serde_json::to_string(&prof).unwrap()).await.unwrap();
    let back: Profile = serde_json::from_str(&proxy.get_profile().await.unwrap()).unwrap();
    assert_eq!(back, prof);
    let e = proxy.set_profile("{\"font_scale\": 9.0}").await.unwrap_err();
    assert_eq!(method_error_name(&e), "org.freedesktop.DBus.Error.InvalidArgs");
}

#[tokio::test]
async fn a_second_instance_cannot_take_the_name() {
    let Some(bus) = start_bus() else { return };
    let _first = start_server(&bus).await.unwrap();
    match start_server(&bus).await {
        Err(ServeError::AlreadyRunning) => {}
        Err(e) => panic!("erreur inattendue : {e}"),
        Ok(_) => panic!("deux instances"),
    }
}

fn rss_kib(pid: u32) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    s.lines().find_map(|l| l.strip_prefix("VmRSS:")).and_then(|v| v.split_whitespace().next()?.parse().ok())
}

#[tokio::test]
async fn real_binary_serves_the_name_once() {
    let Some(bus) = start_bus() else { return };
    let home = tempfile::tempdir().unwrap();
    let spawn = || {
        Command::new(env!("CARGO_BIN_EXE_osmosed"))
            .env_clear()
            .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join(".config"))
            .env("XDG_DATA_HOME", home.path().join(".local/share"))
            .env("XDG_STATE_HOME", home.path().join(".local/state"))
            .env("PATH", "/usr/bin:/bin")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut first = spawn();
    let client = connect(&bus).await;
    let dbus = zbus::fdo::DBusProxy::new(&client).await.unwrap();
    let name = zbus::names::BusName::try_from(ASSISTANT_BUS_NAME).unwrap();
    let mut owned = false;
    for _ in 0..200 {
        if dbus.name_has_owner(name.clone()).await.unwrap() {
            owned = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(owned, "osmosed n'a pas pris son nom");
    let proxy = AssistantProxy::new(&client).await.unwrap();
    let st: LinkStatus = serde_json::from_str(&proxy.link_status().await.unwrap()).unwrap();
    assert!(!st.linked, "aucun identifiant dans ce HOME");
    assert!(st.detail.is_some());
    assert!(home.path().join(".config/osmose/ai.toml").exists(), "réglages par défaut créés");
    if let Some(kib) = rss_kib(first.id()) {
        let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
        eprintln!("RSS d'osmosed ({profile}) après LinkStatus : {kib} Kio");
    }

    // Deuxième instance : refus immédiat (code 2).
    let mut second = spawn();
    let mut code = None;
    for _ in 0..200 {
        if let Some(s) = second.try_wait().unwrap() {
            code = s.code();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if code.is_none() {
        let _ = second.kill();
    }
    assert_eq!(code, Some(2));

    // Arrêt propre sur SIGTERM.
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(first.id() as i32), nix::sys::signal::Signal::SIGTERM).unwrap();
    let mut status = None;
    for _ in 0..200 {
        if let Some(s) = first.try_wait().unwrap() {
            status = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if status.is_none() {
        let _ = first.kill();
    }
    assert!(status.is_some_and(|s| s.success()), "{status:?}");
}

#[tokio::test]
async fn terminal_login_polling_stops_when_the_client_leaves() {
    let Some(bus) = start_bus() else { return };
    let server = start_server(&bus).await.unwrap();
    let claude = server.fakes[&ProviderKind::ClaudeSubscription].clone();
    // Client (osm) sur sa propre connexion : il lance la connexion puis s'en va.
    let client = connect(&bus).await;
    let proxy = AssistantProxy::new(&client).await.unwrap();
    let ch: LoginChallenge = serde_json::from_str(&proxy.start_login("claude_subscription").await.unwrap()).unwrap();
    assert!(ch.terminal_command.is_some());
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert!(claude.status_calls.load(Ordering::SeqCst) >= 1, "vérification pendant que le client est là");
    drop(proxy);
    client.close().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let n = claude.status_calls.load(Ordering::SeqCst);
    // Deux échéances de vérification (3 s) passent : plus aucun lancement.
    tokio::time::sleep(Duration::from_millis(6500)).await;
    assert_eq!(claude.status_calls.load(Ordering::SeqCst), n, "vérifications après le départ du client");
    drop(server);
}
