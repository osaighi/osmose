//! Doubles de test : fournisseur IA scripté et broker factice.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use osmose_ai::types::{Block, Message, Role, StopKind, TurnEvent, TurnOutcome, TurnRequest};
use osmose_ai::{AiError, Provider};
use osmose_proto::assistant::{AiSettings, LinkStatus, LoginChallenge, ProviderKind};
use osmose_proto::broker::ActionResult;
use tokio::sync::{Notify, mpsc, watch};

use crate::broker::BrokerClient;
use crate::providers::ProviderFactory;

pub struct FakeProvider {
    pub kind: ProviderKind,
    pub status_tx: watch::Sender<LinkStatus>,
    /// Messages assistant successifs renvoyés par `turn`.
    pub script: Mutex<VecDeque<Message>>,
    pub requests: Mutex<Vec<TurnRequest>>,
    pub external: bool,
    pub external_calls: Mutex<Vec<(String, String, Option<String>)>>,
    /// `turn` / `run_external` ne rendent jamais la main.
    pub hang: bool,
    /// `run_external` attend ce signal avant de répondre.
    pub gate: Option<Arc<Notify>>,
    /// La connexion se termine dans un terminal (comme `claude auth login`).
    pub terminal: bool,
    /// Nombre d'appels à `status` (chaque appel lance un programme pour Claude Code).
    pub status_calls: AtomicUsize,
}

impl FakeProvider {
    pub fn new(kind: ProviderKind, linked: bool) -> Self {
        let st = LinkStatus {
            linked,
            provider: Some(kind),
            account_label: linked.then(|| "t***@example.org".to_string()),
            detail: (!linked).then(|| "Non connecté.".to_string()),
        };
        Self {
            kind,
            status_tx: watch::channel(st).0,
            script: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
            external: false,
            external_calls: Mutex::new(Vec::new()),
            hang: false,
            gate: None,
            terminal: false,
            status_calls: AtomicUsize::new(0),
        }
    }

    pub fn status_calls(&self) -> usize {
        self.status_calls.load(Ordering::SeqCst)
    }

    pub fn set_linked(&self, linked: bool) {
        let kind = self.kind;
        self.status_tx.send_modify(|s| {
            *s = LinkStatus {
                linked,
                provider: Some(kind),
                account_label: linked.then(|| "t***@example.org".to_string()),
                detail: None,
            }
        });
    }

    pub fn push(&self, m: Message) {
        self.script.lock().unwrap().push_back(m);
    }

    pub fn requests(&self) -> Vec<TurnRequest> {
        self.requests.lock().unwrap().clone()
    }
}

pub fn text(t: &str) -> Message {
    Message { role: Role::Assistant, blocks: vec![Block::Text { text: t.into() }] }
}

pub fn call(id: &str, name: &str, args: serde_json::Value) -> Message {
    Message {
        role: Role::Assistant,
        blocks: vec![Block::ToolCall { id: id.into(), name: name.into(), arguments: args }],
    }
}

/// Enveloppe partagée (le test garde une référence au fournisseur).
pub struct Shared(pub Arc<FakeProvider>);

#[async_trait]
impl Provider for Shared {
    fn kind(&self) -> ProviderKind {
        self.0.kind
    }

    async fn status(&self) -> LinkStatus {
        self.0.status_calls.fetch_add(1, Ordering::SeqCst);
        self.0.status_tx.borrow().clone()
    }

    fn status_watch(&self) -> watch::Receiver<LinkStatus> {
        self.0.status_tx.subscribe()
    }

    async fn start_login(&self) -> Result<LoginChallenge, AiError> {
        if self.0.terminal {
            return Ok(LoginChallenge {
                provider: Some(self.0.kind),
                terminal_command: Some(vec!["/usr/bin/true".into(), "auth".into(), "login".into()]),
                instructions_fr: "Connectez-vous dans le terminal.".into(),
                ..LoginChallenge::default()
            });
        }
        Ok(LoginChallenge {
            provider: Some(self.0.kind),
            authorize_url: Some("https://auth.example.org/authorize?x=1".into()),
            callback_port: Some(1455),
            accepts_callback_paste: true,
            terminal_command: None,
            instructions_fr: "Ouvrez l'adresse.".into(),
        })
    }

    async fn complete_login(&self, input: &str) -> Result<LinkStatus, AiError> {
        if input == "bonne-cle" {
            self.0.set_linked(true);
            Ok(self.0.status_tx.borrow().clone())
        } else {
            Err(AiError::LoginFailed("clé refusée".into()))
        }
    }

    async fn logout(&self) -> Result<LinkStatus, AiError> {
        self.0.set_linked(false);
        Ok(self.0.status_tx.borrow().clone())
    }

    async fn turn(&self, req: &TurnRequest, events: &mpsc::UnboundedSender<TurnEvent>) -> Result<TurnOutcome, AiError> {
        self.0.requests.lock().unwrap().push(req.clone());
        if self.0.hang {
            std::future::pending::<()>().await;
        }
        let msg = self.0.script.lock().unwrap().pop_front().unwrap_or_else(|| text("fin"));
        let t = msg.text();
        if !t.is_empty() {
            let mid = t.char_indices().nth(t.chars().count() / 2).map(|(i, _)| i).unwrap_or(0);
            let _ = events.send(TurnEvent::TextDelta(t[..mid].to_string()));
            let _ = events.send(TurnEvent::TextDelta(t[mid..].to_string()));
        }
        let stop = if msg.tool_calls().is_empty() { StopKind::EndTurn } else { StopKind::ToolUse };
        Ok(TurnOutcome { message: msg, stop, usage: None })
    }

    fn external_agent(&self) -> bool {
        self.0.external
    }

    async fn run_external(
        &self,
        prompt: &str,
        instructions: &str,
        session: Option<&str>,
        events: &mpsc::UnboundedSender<TurnEvent>,
    ) -> Result<(String, Option<String>), AiError> {
        let n = {
            let mut calls = self.0.external_calls.lock().unwrap();
            calls.push((prompt.to_string(), instructions.to_string(), session.map(str::to_string)));
            calls.len()
        };
        if self.0.hang {
            std::future::pending::<()>().await;
        }
        if let Some(g) = &self.0.gate {
            g.notified().await;
        }
        let _ = events.send(TurnEvent::ToolCallStarted("mcp__osmose__system_info".into()));
        let _ = events.send(TurnEvent::TextDelta(format!("réponse {n}")));
        Ok((format!("réponse {n}"), Some(format!("sess-{n}"))))
    }
}

/// Fabrique : fournisseurs factices fournis, les autres non liés.
pub fn factory(fakes: &HashMap<ProviderKind, Arc<FakeProvider>>) -> ProviderFactory {
    let fakes = fakes.clone();
    Arc::new(move |kind: ProviderKind, _s: &AiSettings| -> Box<dyn Provider> {
        let p = fakes.get(&kind).cloned().unwrap_or_else(|| Arc::new(FakeProvider::new(kind, false)));
        Box::new(Shared(p))
    })
}

/// Broker factice : enregistre les actions et renvoie `reply`.
pub struct FakeBroker {
    pub calls: Mutex<Vec<serde_json::Value>>,
    pub reply: Mutex<ActionResult>,
    pub down: bool,
}

impl FakeBroker {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { calls: Mutex::new(Vec::new()), reply: Mutex::new(ActionResult::ok("Fait.")), down: false })
    }

    pub fn calls(&self) -> Vec<serde_json::Value> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl BrokerClient for FakeBroker {
    async fn execute(&self, action_json: &str) -> Result<String, String> {
        if self.down {
            return Err("org.freedesktop.DBus.Error.ServiceUnknown".into());
        }
        self.calls.lock().unwrap().push(serde_json::from_str(action_json).unwrap());
        Ok(serde_json::to_string(&*self.reply.lock().unwrap()).unwrap())
    }
}
