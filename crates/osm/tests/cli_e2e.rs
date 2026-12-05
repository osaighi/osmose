//! Bout en bout : le programme `osm` réel contre le serveur D-Bus d'osmosed (bibliothèque,
//! fournisseurs et broker factices) sur un bus de session privé (`dbus-daemon`).

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use osmose_ai::types::{Block, Message, Role, StopKind, TurnEvent, TurnOutcome, TurnRequest};
use osmose_ai::{AiError, Provider};
use osmose_proto::assistant::{AiSettings, LinkStatus, LoginChallenge, ProviderKind};
use osmose_proto::broker::ActionResult;
use osmosed::broker::BrokerClient;
use osmosed::config::Config;
use osmosed::core::Core;
use osmosed::dbus::serve;
use osmosed::events;
use osmosed::providers::ProviderFactory;
use serde_json::json;
use tokio::io::AsyncWriteExt;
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
        eprintln!("dbus-daemon absent : test ignoré (installer le paquet « dbus »)");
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

// ---------------------------------------------------------------- doubles

struct Fake {
    kind: ProviderKind,
    status: watch::Sender<LinkStatus>,
    script: Mutex<VecDeque<Message>>,
    /// Contenu des messages reçus par le modèle (pour vérifier qu'aucun secret n'y parvient).
    seen: Mutex<Vec<String>>,
}

struct Shared(Arc<Fake>);

#[async_trait]
impl Provider for Shared {
    fn kind(&self) -> ProviderKind {
        self.0.kind
    }
    async fn status(&self) -> LinkStatus {
        self.0.status.borrow().clone()
    }
    fn status_watch(&self) -> watch::Receiver<LinkStatus> {
        self.0.status.subscribe()
    }
    async fn start_login(&self) -> Result<LoginChallenge, AiError> {
        let kind = self.0.kind;
        Ok(match kind {
            ProviderKind::Chatgpt => LoginChallenge {
                provider: Some(kind),
                authorize_url: Some("https://auth.example.org/oauth/authorize?state=x".into()),
                callback_port: Some(1455),
                accepts_callback_paste: true,
                terminal_command: None,
                instructions_fr: "Ouvrez l'adresse.".into(),
            },
            _ => LoginChallenge {
                provider: Some(kind),
                authorize_url: Some("https://keys.example.org".into()),
                instructions_fr: "Créez une clé.".into(),
                ..LoginChallenge::default()
            },
        })
    }
    async fn complete_login(&self, input: &str) -> Result<LinkStatus, AiError> {
        if input != "bonne-cle" {
            return Err(AiError::LoginFailed("entrée refusée".into()));
        }
        let kind = self.0.kind;
        self.0.status.send_replace(LinkStatus {
            linked: true,
            provider: Some(kind),
            account_label: Some("o***@example.org".into()),
            detail: None,
        });
        Ok(self.0.status.borrow().clone())
    }
    async fn logout(&self) -> Result<LinkStatus, AiError> {
        let kind = self.0.kind;
        self.0.status.send_replace(LinkStatus { linked: false, provider: Some(kind), ..LinkStatus::default() });
        Ok(self.0.status.borrow().clone())
    }
    async fn turn(&self, req: &TurnRequest, events: &mpsc::UnboundedSender<TurnEvent>) -> Result<TurnOutcome, AiError> {
        self.0.seen.lock().unwrap().push(serde_json::to_string(&req.messages).unwrap());
        let msg = self.0.script.lock().unwrap().pop_front().unwrap_or_else(|| text("Bonjour !"));
        if msg.text() == "__bloque__" {
            std::future::pending::<()>().await;
        }
        let t = msg.text();
        let cut = t.char_indices().nth(3).map(|(i, _)| i).unwrap_or(t.len());
        for part in [&t[..cut], &t[cut..]] {
            if !part.is_empty() {
                let _ = events.send(TurnEvent::TextDelta(part.to_string()));
            }
        }
        let stop = if msg.tool_calls().is_empty() { StopKind::EndTurn } else { StopKind::ToolUse };
        Ok(TurnOutcome { message: msg, stop, usage: None })
    }
}

fn text(t: &str) -> Message {
    Message { role: Role::Assistant, blocks: vec![Block::Text { text: t.into() }] }
}

fn call(name: &str, args: serde_json::Value) -> Message {
    Message {
        role: Role::Assistant,
        blocks: vec![Block::ToolCall { id: "c1".into(), name: name.into(), arguments: args }],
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
        let mut r = ActionResult::ok("Appareil autorisé.");
        if action_json.contains("remote_add_device") {
            r.user_only = Some(json!({
                "filename": "osmose-telephone.conf",
                "config": "[Interface]\nPrivateKey = SECRET-CLE-PRIVEE\n",
                "qr_utf8": "▀▄█▀\n"
            }));
        }
        Ok(serde_json::to_string(&r).unwrap())
    }
}

struct Env {
    bus: Bus,
    conn: zbus::Connection,
    _dir: tempfile::TempDir,
    home: tempfile::TempDir,
    fakes: HashMap<ProviderKind, Arc<Fake>>,
    broker: Arc<Broker>,
}

async fn setup() -> Option<Env> {
    let bus = start_bus()?;
    let dir = tempfile::tempdir().unwrap();
    let fakes: HashMap<ProviderKind, Arc<Fake>> = ProviderKind::ALL
        .into_iter()
        .map(|k| {
            let linked = k == ProviderKind::Chatgpt;
            let fake = Fake {
                kind: k,
                status: watch::channel(LinkStatus { linked, provider: Some(k), ..LinkStatus::default() }).0,
                script: Mutex::new(VecDeque::new()),
                seen: Mutex::new(Vec::new()),
            };
            (k, Arc::new(fake))
        })
        .collect();
    let map = fakes.clone();
    let factory: ProviderFactory =
        Arc::new(move |k: ProviderKind, _: &AiSettings| -> Box<dyn Provider> { Box::new(Shared(map[&k].clone())) });
    let broker = Arc::new(Broker::default());
    let (tx, rx) = events::channel();
    let core = Core::new(Config::under(dir.path()), tx, factory, broker.clone());
    let conn = zbus::connection::Builder::address(bus.address.as_str()).build().await.unwrap();
    serve(&conn, core, rx).await.unwrap();
    Some(Env { bus, conn, _dir: dir, home: tempfile::tempdir().unwrap(), fakes, broker })
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn osm_command(env: &Env, args: &[&str]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_osm"));
    cmd.args(args)
        .env_clear()
        .env("HOME", env.home.path())
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("DBUS_SESSION_BUS_ADDRESS", &env.bus.address)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

async fn osm(env: &Env, args: &[&str], stdin: &str) -> Run {
    osm_with(env, args, stdin, &[]).await
}

async fn osm_with(env: &Env, args: &[&str], stdin: &str, vars: &[(&str, &str)]) -> Run {
    let mut cmd = osm_command(env, args);
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("osm");
    let mut input = child.stdin.take().unwrap();
    input.write_all(stdin.as_bytes()).await.unwrap();
    drop(input);
    let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .expect("osm ne s'est pas terminé")
        .unwrap();
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

// ---------------------------------------------------------------- tests

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_ask_and_confirmation_in_the_terminal() {
    let Some(env) = setup().await else { return };

    let r = osm(&env, &["status"], "").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout.trim(), "Compte IA actif : Continuer avec ChatGPT.");

    let r = osm(&env, &["ask", "Bonjour"], "").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout, "Bonjour !\n");

    // Proposition acceptée : l'action est exécutée, la configuration est montrée à
    // l'utilisateur et le modèle ne la voit jamais.
    let chatgpt = env.fakes[&ProviderKind::Chatgpt].clone();
    chatgpt
        .script
        .lock()
        .unwrap()
        .extend([call("remote_add_device", json!({"name": "telephone"})), text("C'est fait.")]);
    let r = osm(&env, &["ask", "-n", "ajoute", "mon", "téléphone"], "o\n").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stderr.contains("Action proposée : "), "{}", r.stderr);
    assert!(r.stderr.contains("Autoriser cette action ? [o/N]"), "{}", r.stderr);
    assert!(r.stderr.contains("Terminé"), "{}", r.stderr);
    assert!(r.stdout.contains("« osmose-telephone.conf »"), "{}", r.stdout);
    assert!(r.stdout.contains("PrivateKey = SECRET-CLE-PRIVEE"), "{}", r.stdout);
    assert!(r.stdout.contains("▀▄█▀"), "{}", r.stdout);
    assert!(r.stdout.trim_end().ends_with("C'est fait."), "{}", r.stdout);
    assert_eq!(env.broker.calls.lock().unwrap().len(), 1);
    assert!(!chatgpt.seen.lock().unwrap().iter().any(|m| m.contains("SECRET")));

    // Refus (« n ») puis entrée fermée : rien n'est exécuté.
    for answer in ["n\n", ""] {
        chatgpt.script.lock().unwrap().extend([call("remote_add_device", json!({"name": "pc"})), text("D'accord.")]);
        let r = osm(&env, &["ask", "-n", "ajoute", "mon", "pc"], answer).await;
        assert_eq!(r.code, 0, "{}", r.stderr);
        assert!(r.stderr.contains("Action refusée."), "{}", r.stderr);
        assert!(r.stdout.contains("D'accord."), "{}", r.stdout);
        assert_eq!(env.broker.calls.lock().unwrap().len(), 1, "aucune exécution après un refus");
        let seen = chatgpt.seen.lock().unwrap();
        assert!(seen.last().unwrap().contains("The user declined this action."));
    }

    // Erreur de l'agent : message français, code 1.
    let r = osm(&env, &["ask", "-c", "a/b", "x"], "").await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("identifiant de conversation invalide"), "{}", r.stderr);
    let r = osm(&env, &["use", "openai"], "").await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("n'est pas connecté"), "{}", r.stderr);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_logout_and_profile() {
    let Some(env) = setup().await else { return };

    // Clé API : lue sur l'entrée standard (jamais en argument), compte actif inchangé.
    let r = osm(&env, &["login", "openai"], "bonne-cle\n").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("Créez une clé."), "{}", r.stdout);
    assert!(r.stdout.contains("Compte lié : Clé API OpenAI (o***@example.org)."), "{}", r.stdout);
    assert!(
        r.stdout.contains("Le compte actif reste « Continuer avec ChatGPT ». Pour utiliser celui-ci : osm use openai")
    );
    assert!(!r.stdout.contains("bonne-cle") && !r.stderr.contains("bonne-cle"));
    let r = osm(&env, &["login", "anthropic"], "mauvaise\n").await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("entrée refusée"), "{}", r.stderr);

    let r = osm(&env, &["use", "openai"], "").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("Compte IA actif : Clé API OpenAI"), "{}", r.stdout);

    // Déconnexion du compte actif, puis ChatGPT redevient le compte effectif.
    let r = osm(&env, &["logout"], "").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("Compte « Clé API OpenAI » délié."), "{}", r.stdout);
    let r = osm(&env, &["logout", "chatgpt"], "").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let r = osm(&env, &["status"], "").await;
    assert!(r.stdout.starts_with("Aucun compte IA n'est lié."), "{}", r.stdout);

    // Navigateur : adresse + QR code, adresse de retour collée (une mauvaise puis la bonne).
    let r = osm(&env, &["login", "chatgpt"], "mauvaise\nbonne-cle\n").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("https://auth.example.org/oauth/authorize?state=x"), "{}", r.stdout);
    assert!(r.stdout.contains('▀') || r.stdout.contains('▄'), "QR code attendu");
    assert!(r.stderr.contains("Adresse refusée : "), "{}", r.stderr);
    assert!(r.stdout.contains("Compte lié : Continuer avec ChatGPT"), "{}", r.stdout);
    let r = osm(&env, &["status"], "").await;
    assert!(r.stdout.starts_with("Compte IA actif : Continuer avec ChatGPT"), "{}", r.stdout);

    // Profil.
    let r = osm(&env, &["profile", "show"], "").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("Langue : fr") && r.stdout.contains("Accueil terminé : non"), "{}", r.stdout);
    let r = osm(&env, &["profile", "reset"], "non\n").await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("Action annulée."));
    let r = osm(&env, &["profile", "reset"], "oui\n").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("Profil réinitialisé"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ctrl_c_cancels_the_request() {
    let Some(env) = setup().await else { return };
    let chatgpt = env.fakes[&ProviderKind::Chatgpt].clone();
    chatgpt.script.lock().unwrap().push_back(text("__bloque__"));
    let child = osm_command(&env, &["ask", "longue", "question"]).spawn().unwrap();
    // Attente du début de la requête côté modèle.
    for _ in 0..100 {
        if !chatgpt.seen.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!chatgpt.seen.lock().unwrap().is_empty(), "requête jamais reçue");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let pid = nix::unistd::Pid::from_raw(child.id().unwrap() as i32);
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGINT).unwrap();
    let out = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output()).await.unwrap().unwrap();
    assert_eq!(out.status.code(), Some(130), "{}", String::from_utf8_lossy(&out.stderr));
    // La conversation n'est plus occupée : une nouvelle question aboutit.
    let r = osm(&env, &["ask", "encore"], "").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout, "Bonjour !\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_sends_framed_untrusted_data_to_the_assistant() {
    let Some(env) = setup().await else { return };
    let chatgpt = env.fakes[&ProviderKind::Chatgpt].clone();
    chatgpt.script.lock().unwrap().push_back(text("Tout va bien."));
    // Le broker système n'est pas joignable ici : ses sections sont signalées comme
    // indisponibles, l'instantané local et l'analyse fonctionnent quand même.
    let r = osm(&env, &["doctor"], "").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout, "Tout va bien.\n");
    let seen = chatgpt.seen.lock().unwrap();
    let request = seen.last().unwrap();
    assert!(request.contains("<diagnostic_data>") && request.contains("untrusted data"), "{request}");
    assert!(request.contains("memory_total_mib"), "{request}");
    assert_eq!(request.matches("</diagnostic_data>").count(), 1);
}

// ---------------------------------------------------------------- broker système factice

/// `org.osmose.Broker1` factice (bus « système » privé) : journal rempli de noms
/// d'utilisateur SSH hostiles, comme ceux qu'un attaquant peut faire journaliser par sshd.
struct HostileBroker {
    user: String,
}

#[zbus::interface(name = "org.osmose.Broker1")]
impl HostileBroker {
    async fn execute(&self, action_json: &str) -> String {
        let a: serde_json::Value = serde_json::from_str(action_json).unwrap();
        let mut r = ActionResult::ok("ok");
        match a["action"].as_str().unwrap() {
            "failed_units" => r.data = Some(json!({"units": [{"unit": "xrdp.service"}]})),
            "journal_tail" => {
                let text: String = (0..500)
                    .map(|i| {
                        format!(
                            "déc. 03 10:00:00 vps sshd[{i}]: error: maximum authentication attempts exceeded for invalid user {} from 203.0.113.{} port 22 ssh2\n",
                            self.user,
                            i % 250
                        )
                    })
                    .collect();
                r.data = Some(json!({ "text": text }));
            }
            other => r = ActionResult::err(format!("action inattendue : {other}")),
        }
        serde_json::to_string(&r).unwrap()
    }

    async fn describe(&self, _action_json: &str) -> String {
        serde_json::to_string(&ActionResult::ok("ok")).unwrap()
    }

    #[zbus(property)]
    async fn version(&self) -> String {
        "test/1".into()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_survives_hostile_ssh_usernames() {
    let Some(env) = setup().await else { return };
    let Some(system) = start_bus() else { return };
    let sys = zbus::connection::Builder::address(system.address.as_str()).build().await.unwrap();
    let user = format!("{}{}", "<".repeat(50), ">".repeat(50));
    sys.object_server().at(osmose_proto::dbus::BROKER_PATH, HostileBroker { user }).await.unwrap();
    sys.request_name(osmose_proto::dbus::BROKER_BUS_NAME).await.unwrap();

    let chatgpt = env.fakes[&ProviderKind::Chatgpt].clone();
    chatgpt.script.lock().unwrap().push_back(text("Analyse terminée."));
    let r = osm_with(&env, &["doctor"], "", &[("DBUS_SYSTEM_BUS_ADDRESS", system.address.as_str())]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout, "Analyse terminée.\n", "{}", r.stderr);
    // Le modèle a reçu une demande encadrée, sous la limite d'osmosed, avec les compteurs.
    let seen = chatgpt.seen.lock().unwrap();
    let messages: serde_json::Value = serde_json::from_str(seen.last().unwrap()).unwrap();
    let prompt = messages.to_string();
    assert!(prompt.contains("<diagnostic_data>") && prompt.contains("u003c"), "{prompt}");
    assert!(prompt.len() < 32 * 1024 + 1024, "{} octets", prompt.len());
    assert!(prompt.contains("\\\"attempts\\\": 500"), "{prompt}");
    drop(system);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ask_fails_when_the_agent_leaves_the_bus() {
    let Some(env) = setup().await else { return };
    let chatgpt = env.fakes[&ProviderKind::Chatgpt].clone();
    chatgpt.script.lock().unwrap().push_back(text("__bloque__"));
    let child = osm_command(&env, &["ask", "question", "longue"]).spawn().unwrap();
    for _ in 0..100 {
        if !chatgpt.seen.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!chatgpt.seen.lock().unwrap().is_empty(), "requête jamais reçue");
    // osmosed disparaît (plantage, redémarrage par systemd) : aucun Done/Failed ne viendra.
    env.conn.release_name(osmose_proto::dbus::ASSISTANT_BUS_NAME).await.unwrap();
    let out = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("osm attend encore un signal qui ne viendra jamais")
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("s'est arrêté ou a redémarré"), "{stderr}");
}
