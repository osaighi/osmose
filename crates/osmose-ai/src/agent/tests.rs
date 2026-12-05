use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use osmose_proto::assistant::{LinkStatus, LoginChallenge, ProviderKind};
use serde_json::json;
use tokio::sync::{Barrier, mpsc, watch};

use super::*;
use crate::types::{Effort, TurnOutcome};

/// Fournisseur factice : renvoie des tours scriptés et mémorise les requêtes reçues.
struct FakeProvider {
    script: Mutex<VecDeque<TurnOutcome>>,
    /// Tour renvoyé indéfiniment une fois le script épuisé.
    repeat: Option<TurnOutcome>,
    seen: Mutex<Vec<Vec<Message>>>,
    status: watch::Sender<LinkStatus>,
}

impl FakeProvider {
    fn new(script: Vec<TurnOutcome>, repeat: Option<TurnOutcome>) -> Self {
        Self {
            script: Mutex::new(script.into()),
            repeat,
            seen: Mutex::new(Vec::new()),
            status: watch::channel(LinkStatus::default()).0,
        }
    }
}

#[async_trait]
impl Provider for FakeProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::AnthropicApiKey
    }
    async fn status(&self) -> LinkStatus {
        LinkStatus::default()
    }
    fn status_watch(&self) -> watch::Receiver<LinkStatus> {
        self.status.subscribe()
    }
    async fn start_login(&self) -> Result<LoginChallenge, AiError> {
        Err(AiError::Unsupported("test".into()))
    }
    async fn complete_login(&self, _input: &str) -> Result<LinkStatus, AiError> {
        Err(AiError::Unsupported("test".into()))
    }
    async fn logout(&self) -> Result<LinkStatus, AiError> {
        Err(AiError::Unsupported("test".into()))
    }
    async fn turn(&self, req: &TurnRequest, events: &mpsc::UnboundedSender<TurnEvent>) -> Result<TurnOutcome, AiError> {
        self.seen.lock().unwrap().push(req.messages.clone());
        let next = self.script.lock().unwrap().pop_front().or_else(|| self.repeat.clone());
        let out = next.ok_or_else(|| AiError::Internal("script épuisé".into()))?;
        let text = out.message.text();
        if !text.is_empty() {
            let _ = events.send(TurnEvent::TextDelta(text));
        }
        Ok(out)
    }
}

/// Exécuteur factice : attend que `parallel` appels soient en cours simultanément (barrière),
/// ce qui échoue (délai) si les appels sont exécutés l'un après l'autre.
struct FakeExecutor {
    barrier: Barrier,
    calls: Mutex<Vec<(String, String, serde_json::Value)>>,
}

impl FakeExecutor {
    fn new(parallel: usize) -> Self {
        Self { barrier: Barrier::new(parallel.max(1)), calls: Mutex::new(Vec::new()) }
    }
}

#[async_trait]
impl ToolExecutor for FakeExecutor {
    async fn call(&self, call_id: &str, name: &str, arguments: &serde_json::Value) -> ToolOutput {
        self.calls.lock().unwrap().push((call_id.into(), name.into(), arguments.clone()));
        self.barrier.wait().await;
        ToolOutput { content: format!("résultat de {name}"), is_error: name == "failed_units" }
    }
}

fn assistant(blocks: Vec<Block>, stop: StopKind) -> TurnOutcome {
    TurnOutcome { message: Message { role: Role::Assistant, blocks }, stop, usage: None }
}

fn call(id: &str, name: &str) -> Block {
    Block::ToolCall { id: id.into(), name: name.into(), arguments: json!({"x": id}) }
}

fn text(t: &str) -> Block {
    Block::Text { text: t.into() }
}

fn request() -> TurnRequest {
    TurnRequest {
        instructions: "sys".into(),
        messages: vec![Message::user_text("Bonjour")],
        tools: Vec::new(),
        effort: Effort::Medium,
    }
}

fn drain(rx: &mut mpsc::UnboundedReceiver<TurnEvent>) -> Vec<TurnEvent> {
    let mut v = Vec::new();
    while let Ok(e) = rx.try_recv() {
        v.push(e);
    }
    v
}

#[tokio::test]
async fn parallel_calls_single_results_message() {
    let provider = FakeProvider::new(
        vec![
            assistant(
                vec![
                    text("Je regarde."),
                    call("c1", "system_info"),
                    call("c2", "failed_units"),
                    call("c3", "remote_list_devices"),
                ],
                StopKind::ToolUse,
            ),
            assistant(vec![text("Tout va bien.")], StopKind::EndTurn),
        ],
        None,
    );
    let exec = FakeExecutor::new(3);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = tokio::time::timeout(Duration::from_secs(5), run_agent(&provider, request(), &exec, &tx))
        .await
        .expect("les appels doivent être exécutés en parallèle")
        .unwrap();

    assert_eq!(run.final_text, "Tout va bien.");
    assert_eq!(run.appended.len(), 3);
    assert_eq!(run.appended[0].role, Role::Assistant);
    // Un seul message utilisateur contenant tous les résultats, dans l'ordre des appels.
    assert_eq!(
        run.appended[1],
        Message {
            role: Role::User,
            blocks: vec![
                Block::ToolResult { call_id: "c1".into(), content: "résultat de system_info".into(), is_error: false },
                Block::ToolResult { call_id: "c2".into(), content: "résultat de failed_units".into(), is_error: true },
                Block::ToolResult {
                    call_id: "c3".into(),
                    content: "résultat de remote_list_devices".into(),
                    is_error: false
                },
            ]
        }
    );
    assert_eq!(run.appended[2].text(), "Tout va bien.");
    assert_eq!(exec.calls.lock().unwrap().len(), 3);
    assert!(
        exec.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(id, name, args)| id == "c2" && name == "failed_units" && args == &json!({"x": "c2"}))
    );

    // Le second tour a reçu tout l'historique : question, appels, résultats.
    let seen = provider.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].len(), 1);
    assert_eq!(seen[1].len(), 3);
    assert_eq!(seen[1][2], run.appended[1]);

    let evs = drain(&mut rx);
    let started: Vec<_> = evs
        .iter()
        .filter_map(|e| if let TurnEvent::ToolCallStarted(n) = e { Some(n.as_str()) } else { None })
        .collect();
    assert_eq!(started, vec!["system_info", "failed_units", "remote_list_devices"]);
}

#[tokio::test]
async fn stops_without_tool_calls() {
    let provider = FakeProvider::new(vec![assistant(vec![text("Salut")], StopKind::EndTurn)], None);
    let exec = FakeExecutor::new(1);
    let (tx, _rx) = mpsc::unbounded_channel();
    let run = run_agent(&provider, request(), &exec, &tx).await.unwrap();
    assert_eq!(run.final_text, "Salut");
    assert_eq!(run.appended.len(), 1);
    assert!(exec.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn refusal_executes_nothing() {
    let provider = FakeProvider::new(
        vec![assistant(vec![call("c1", "install_packages")], StopKind::Refusal(Some("cyber".into())))],
        None,
    );
    let exec = FakeExecutor::new(1);
    let (tx, _rx) = mpsc::unbounded_channel();
    let run = run_agent(&provider, request(), &exec, &tx).await.unwrap();
    assert!(exec.calls.lock().unwrap().is_empty());
    assert!(run.final_text.contains("refusé"));
    assert!(run.final_text.contains("cyber"));
    assert_eq!(run.appended, vec![Message { role: Role::Assistant, blocks: vec![text(&run.final_text)] }]);
}

#[tokio::test]
async fn truncated_tool_call_is_not_executed() {
    let provider = FakeProvider::new(
        vec![assistant(vec![text("Je lance"), call("c1", "install_packages")], StopKind::MaxTokens)],
        None,
    );
    let exec = FakeExecutor::new(1);
    let (tx, _rx) = mpsc::unbounded_channel();
    let run = run_agent(&provider, request(), &exec, &tx).await.unwrap();
    assert!(exec.calls.lock().unwrap().is_empty());
    assert!(run.final_text.starts_with("Je lance"));
    assert!(run.appended.iter().all(|m| m.tool_calls().is_empty()));
}

#[tokio::test]
async fn max_steps() {
    let provider = FakeProvider::new(Vec::new(), Some(assistant(vec![call("c", "system_info")], StopKind::ToolUse)));
    let exec = FakeExecutor::new(1);
    let (tx, _rx) = mpsc::unbounded_channel();
    let run = run_agent(&provider, request(), &exec, &tx).await.unwrap();
    assert_eq!(provider.seen.lock().unwrap().len(), MAX_STEPS);
    assert_eq!(exec.calls.lock().unwrap().len(), MAX_STEPS);
    assert_eq!(run.final_text, max_steps_message());
    assert!(run.final_text.contains(&MAX_STEPS.to_string()));
    // assistant + résultats par étape, puis le message final.
    assert_eq!(run.appended.len(), 2 * MAX_STEPS + 1);
    assert_eq!(run.appended.last().unwrap().role, Role::Assistant);
}

#[tokio::test]
async fn provider_error_is_propagated() {
    let provider = FakeProvider::new(Vec::new(), None);
    let exec = FakeExecutor::new(1);
    let (tx, _rx) = mpsc::unbounded_channel();
    assert!(matches!(run_agent(&provider, request(), &exec, &tx).await, Err(AiError::Internal(_))));
}
