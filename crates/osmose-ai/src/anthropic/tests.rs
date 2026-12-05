use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use wiremock::matchers::{body_string_contains, header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;
use crate::sse::SseParser;
use crate::types::Effort;

const KEY: &str = "sk-ant-api03-0123456789abcdefghijKLMNOP";
const ALL: Features = Features { fallbacks: true, thinking_binding: true };

fn run(sse: &str, kind: ProviderKind) -> (Result<TurnOutcome, AiError>, Vec<TurnEvent>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut state = MessagesState::new(kind);
    let mut result = Err(AiError::Network("message_stop absent".into()));
    for ev in SseParser::new().feed(sse.as_bytes()).unwrap() {
        let v: Value = serde_json::from_str(&ev.data).unwrap();
        match state.on_event(&v, &tx) {
            Ok(Some(o)) => {
                result = Ok(o);
                break;
            }
            Ok(None) => {}
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    let mut evs = Vec::new();
    while let Ok(e) = rx.try_recv() {
        evs.push(e);
    }
    (result, evs)
}

fn sse(events: &[Value]) -> String {
    events.iter().map(|e| format!("event: {}\ndata: {}\n\n", e["type"].as_str().unwrap(), e)).collect()
}

fn start(index: u64, block: Value) -> Value {
    json!({"type": "content_block_start", "index": index, "content_block": block})
}

fn delta(index: u64, d: Value) -> Value {
    json!({"type": "content_block_delta", "index": index, "delta": d})
}

fn stop(index: u64) -> Value {
    json!({"type": "content_block_stop", "index": index})
}

fn message_start() -> Value {
    json!({"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": "claude-opus-5-5",
        "content": [], "usage": {"input_tokens": 10, "cache_creation_input_tokens": 100, "cache_read_input_tokens": 1000, "output_tokens": 1}}})
}

fn message_end(reason: &str, details: Value) -> Vec<Value> {
    vec![
        json!({"type": "message_delta", "delta": {"stop_reason": reason, "stop_sequence": null, "stop_details": details}, "usage": {"output_tokens": 42}}),
        json!({"type": "message_stop"}),
    ]
}

fn texts(evs: &[TurnEvent]) -> String {
    evs.iter().filter_map(|e| if let TurnEvent::TextDelta(t) = e { Some(t.as_str()) } else { None }).collect()
}

// ------------------------------------------------------------------ flux SSE

#[test]
fn thinking_text_and_tool_use() {
    let mut evs = vec![
        message_start(),
        start(0, json!({"type": "thinking", "thinking": "", "signature": ""})),
        delta(0, json!({"type": "thinking_delta", "thinking": ""})),
        delta(0, json!({"type": "signature_delta", "signature": "EqQBCgIYAhIM"})),
        stop(0),
        json!({"type": "ping"}),
        start(1, json!({"type": "text", "text": ""})),
        delta(1, json!({"type": "text_delta", "text": "Je vérifie "})),
        delta(1, json!({"type": "text_delta", "text": "le disque."})),
        stop(1),
        start(2, json!({"type": "tool_use", "id": "toolu_01", "name": "system_info", "input": {}})),
        delta(2, json!({"type": "input_json_delta", "partial_json": ""})),
        delta(2, json!({"type": "input_json_delta", "partial_json": "{\"detail\": "})),
        delta(2, json!({"type": "input_json_delta", "partial_json": "\"disk\"}"})),
        stop(2),
        start(3, json!({"type": "tool_use", "id": "toolu_02", "name": "failed_units", "input": {}})),
        stop(3),
    ];
    evs.extend(message_end("tool_use", Value::Null));
    let (out, events) = run(&sse(&evs), ProviderKind::AnthropicApiKey);
    let out = out.unwrap();
    assert_eq!(texts(&events), "Je vérifie le disque.");
    assert_eq!(out.stop, StopKind::ToolUse);
    assert_eq!(out.usage, Some(Usage { input_tokens: 1110, output_tokens: 42 }));
    assert_eq!(
        out.message.blocks,
        vec![
            Block::Opaque {
                provider: ProviderKind::AnthropicApiKey,
                item: json!({"type": "thinking", "thinking": "", "signature": "EqQBCgIYAhIM"})
            },
            Block::Text { text: "Je vérifie le disque.".into() },
            Block::ToolCall { id: "toolu_01".into(), name: "system_info".into(), arguments: json!({"detail": "disk"}) },
            Block::ToolCall { id: "toolu_02".into(), name: "failed_units".into(), arguments: json!({}) },
        ]
    );
    // Rejoué tel quel (bloc de réflexion inchangé, appels en tool_use).
    let replay = messages_value(&[Message::user_text("Q"), out.message.clone()], ProviderKind::AnthropicApiKey);
    assert_eq!(replay[1]["content"][0], json!({"type": "thinking", "thinking": "", "signature": "EqQBCgIYAhIM"}));
    assert_eq!(
        replay[1]["content"][2],
        json!({"type": "tool_use", "id": "toolu_01", "name": "system_info", "input": {"detail": "disk"}})
    );
    // Un autre fournisseur ne rejoue pas ce bloc.
    let other = messages_value(&[Message::user_text("Q"), out.message], ProviderKind::ClaudeConsole);
    assert_eq!(other[1]["content"][0]["type"], "text");
}

#[test]
fn refusal_and_redacted_thinking() {
    let mut evs = vec![
        message_start(),
        start(0, json!({"type": "redacted_thinking", "data": "EmwKAhgBEgy3"})),
        stop(0),
        start(1, json!({"type": "text", "text": "Je "})),
        stop(1),
    ];
    evs.extend(message_end("refusal", json!({"type": "refusal", "category": "cyber", "explanation": null})));
    let (out, events) = run(&sse(&evs), ProviderKind::ClaudeConsole);
    let out = out.unwrap();
    assert_eq!(out.stop, StopKind::Refusal(Some("cyber".into())));
    assert_eq!(texts(&events), "Je ");
    assert_eq!(
        out.message.blocks[0],
        Block::Opaque {
            provider: ProviderKind::ClaudeConsole,
            item: json!({"type": "redacted_thinking", "data": "EmwKAhgBEgy3"})
        }
    );
    // Catégorie absente : refus quand même.
    let mut evs = vec![message_start()];
    evs.extend(message_end("refusal", Value::Null));
    assert_eq!(run(&sse(&evs), ProviderKind::ClaudeConsole).0.unwrap().stop, StopKind::Refusal(None));
}

#[test]
fn mid_stream_fallback_follows_echo_rules() {
    let mut evs = vec![
        message_start(),
        start(0, json!({"type": "thinking", "thinking": "", "signature": "sigA"})),
        stop(0),
        start(1, json!({"type": "text", "text": ""})),
        delta(1, json!({"type": "text_delta", "text": "Voici "})),
        stop(1),
        start(2, json!({"type": "tool_use", "id": "toolu_old", "name": "install_packages", "input": {}})),
        delta(2, json!({"type": "input_json_delta", "partial_json": "{\"pack"})),
        stop(2),
        start(3, json!({"type": "fallback", "from": {"model": "claude-opus-5-5"}, "to": {"model": "claude-opus-5"}})),
        stop(3),
        start(4, json!({"type": "thinking", "thinking": "", "signature": "sigB"})),
        stop(4),
        start(5, json!({"type": "text", "text": "la suite."})),
        stop(5),
        start(6, json!({"type": "tool_use", "id": "toolu_new", "name": "system_info", "input": {}})),
        delta(6, json!({"type": "input_json_delta", "partial_json": "{}"})),
        stop(6),
    ];
    evs.extend(message_end("tool_use", Value::Null));
    let (out, events) = run(&sse(&evs), ProviderKind::AnthropicApiKey);
    let out = out.unwrap();
    let kinds: Vec<String> = out
        .message
        .blocks
        .iter()
        .map(|b| match b {
            Block::Text { text } => format!("text:{text}"),
            Block::ToolCall { id, .. } => format!("call:{id}"),
            Block::Opaque { item, .. } => {
                format!("{}:{}", item["type"].as_str().unwrap(), item["signature"].as_str().unwrap_or(""))
            }
            Block::ToolResult { .. } => unreachable!(),
        })
        .collect();
    // Avant le bloc fallback : réflexion et appel partiel omis, texte conservé.
    assert_eq!(kinds, ["text:Voici ", "fallback:", "thinking:sigB", "text:la suite.", "call:toolu_new"]);
    assert_eq!(out.message.tool_calls().len(), 1);
    assert!(events.iter().any(|e| matches!(e, TurnEvent::Notice(n) if n.contains("claude-opus-5"))));
    assert_eq!(texts(&events), "Voici la suite.");
}

#[test]
fn stream_errors() {
    // Pas de message_stop : échec.
    let evs = vec![message_start(), start(0, json!({"type": "text", "text": "Bon"})), stop(0)];
    assert!(run(&sse(&evs), ProviderKind::AnthropicApiKey).0.is_err());
    // Événement d'erreur en cours de flux.
    let evs =
        vec![message_start(), json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})];
    assert!(matches!(run(&sse(&evs), ProviderKind::AnthropicApiKey).0, Err(AiError::Unavailable(_))));
    // JSON d'appel invalide : jamais transmis tel quel comme arguments valides.
    let mut evs = vec![
        message_start(),
        start(0, json!({"type": "tool_use", "id": "t", "name": "system_info", "input": {}})),
        delta(0, json!({"type": "input_json_delta", "partial_json": "{\"a\": "})),
    ];
    evs.extend(message_end("max_tokens", Value::Null));
    let out = run(&sse(&evs), ProviderKind::AnthropicApiKey).0.unwrap();
    assert_eq!(out.stop, StopKind::MaxTokens);
    assert!(out.message.tool_calls()[0].2.get("_invalid_json").is_some());
}

#[test]
fn error_mapping() {
    let credit = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#;
    assert!(matches!(map_http_error(400, credit), AiError::UsageLimit(_)));
    assert!(matches!(
        map_http_error(
            401,
            r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#
        ),
        AiError::ReauthRequired(_)
    ));
    assert!(matches!(map_http_error(402, "{}"), AiError::UsageLimit(_)));
    assert!(matches!(
        map_http_error(404, r#"{"error":{"type":"not_found_error","message":"model: x"}}"#),
        AiError::Rejected(_)
    ));
    assert!(matches!(map_http_error(413, ""), AiError::Rejected(_)));
    assert!(matches!(map_http_error(429, ""), AiError::UsageLimit(_)));
    assert!(matches!(
        map_http_error(529, r#"{"error":{"type":"overloaded_error","message":"Overloaded"}}"#),
        AiError::Unavailable(_)
    ));
    assert!(matches!(
        map_http_error(504, r#"{"error":{"type":"timeout_error","message":"timeout"}}"#),
        AiError::Unavailable(_)
    ));
    let e = map_http_error(400, r#"{"error":{"type":"invalid_request_error","message":"messages.1: bad\u0007"}}"#);
    assert!(matches!(&e, AiError::Rejected(m) if m == "messages.1: bad"), "{e:?}");
}

// ------------------------------------------------------------------ requête

#[test]
fn messages_alternate_and_tool_results_come_first() {
    let k = ProviderKind::AnthropicApiKey;
    let history = vec![
        Message { role: Role::Assistant, blocks: vec![Block::Text { text: "orphelin".into() }] },
        Message::user_text("Bonjour"),
        Message::user_text("   "),
        Message::user_text("Encore"),
        Message {
            role: Role::Assistant,
            blocks: vec![
                Block::Opaque { provider: ProviderKind::Chatgpt, item: json!({"type": "reasoning"}) },
                Block::Text { text: String::new() },
                Block::ToolCall { id: "c1".into(), name: "system_info".into(), arguments: json!("pas un objet") },
            ],
        },
        Message { role: Role::User, blocks: vec![Block::Text { text: "au fait".into() }] },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult { call_id: "c1".into(), content: String::new(), is_error: true }],
        },
    ];
    let v = messages_value(&history, k);
    assert_eq!(
        Value::Array(v),
        json!([
            {"role": "user", "content": [{"type": "text", "text": "Bonjour"}, {"type": "text", "text": "Encore"}]},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "c1", "name": "system_info", "input": {}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "c1", "content": "(no output)", "is_error": true},
                {"type": "text", "text": "au fait"}
            ]}
        ])
    );
}

fn request() -> TurnRequest {
    TurnRequest {
        instructions: "You are Osmose.".into(),
        messages: vec![Message::user_text("Salut")],
        tools: osmose_proto::tools::catalog().into_iter().take(2).collect(),
        effort: Effort::Low,
    }
}

#[test]
fn request_body() {
    let b = build_body("claude-opus-5-5", &request(), ProviderKind::ClaudeConsole, ALL);
    assert_eq!(b["model"], "claude-opus-5-5");
    assert_eq!(b["max_tokens"], MAX_TOKENS);
    assert_eq!(b["stream"], true);
    assert_eq!(b["thinking"], json!({"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}));
    assert_eq!(b["output_config"], json!({"effort": "low"}));
    assert_eq!(b["fallbacks"], "default");
    assert_eq!(b["cache_control"], json!({"type": "ephemeral"}));
    assert_eq!(
        b["system"],
        json!([{"type": "text", "text": "You are Osmose.", "cache_control": {"type": "ephemeral"}}])
    );
    assert_eq!(b["tool_choice"], json!({"type": "auto"}));
    assert_eq!(b["tools"][0]["strict"], true);
    assert!(b["tools"][0]["input_schema"].is_object());
    assert!(b["tools"][0].get("eager_input_streaming").is_none());
    for absent in ["temperature", "top_p", "top_k", "budget_tokens"] {
        assert!(b.get(absent).is_none(), "{absent}");
    }
    assert_eq!(ALL.betas(), [BETA_FALLBACK, BETA_THINKING_BINDING]);

    let mut req = request();
    req.instructions.clear();
    req.tools.clear();
    let b = build_body("m", &req, ProviderKind::ClaudeConsole, Features { fallbacks: false, thinking_binding: false });
    assert!(
        b.get("system").is_none()
            && b.get("tools").is_none()
            && b.get("tool_choice").is_none()
            && b.get("fallbacks").is_none()
    );
    assert_eq!(b["thinking"], json!({"type": "adaptive"}));
}

// ------------------------------------------------------------------ clé API (HTTP)

const SSE_OK: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Bonjour\"}}\n\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_details\":null},\"usage\":{\"output_tokens\":3}}\n\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\n";

fn config(server: &MockServer, dir: &Path) -> AnthropicConfig {
    AnthropicConfig {
        api_base: server.uri(),
        store: CredentialStore::at(dir.join("creds")),
        ant_program: Some(dir.join("absent/ant")),
        path_env: None,
        home: dir.to_path_buf(),
    }
}

#[tokio::test]
async fn api_key_login_and_turn() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let p = Anthropic::with_config(ProviderKind::AnthropicApiKey, AiSettings::default(), config(&server, dir.path()));
    assert!(!p.status().await.linked);
    let (tx, _rx) = mpsc::unbounded_channel();
    assert!(matches!(p.turn(&request(), &tx).await, Err(AiError::NotLinked)));
    assert!(p.complete_login("sk-proj-0123456789abcdefghij").await.is_err());
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(query_param("limit", "1"))
        .and(header("x-api-key", KEY))
        .and(header("anthropic-version", ANTHROPIC_VERSION))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [], "has_more": false})))
        .expect(1)
        .mount(&server)
        .await;
    let st = p.complete_login(KEY).await.unwrap();
    assert!(st.linked);
    assert_eq!(st.account_label.as_deref(), Some("Clé API Anthropic"));
    let file = dir.path().join("creds/anthropic_api_key.json");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", KEY))
        .and(header("anthropic-version", ANTHROPIC_VERSION))
        .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
        .expect(1)
        .mount(&server)
        .await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let out = p.turn(&request(), &tx).await.unwrap();
    assert_eq!(out.message.text(), "Bonjour");
    assert_eq!(out.stop, StopKind::EndTurn);
    assert_eq!(rx.try_recv().unwrap(), TurnEvent::TextDelta("Bonjour".into()));
    let reqs = server.received_requests().await.unwrap();
    let msg = reqs.iter().find(|r| r.url.path() == "/v1/messages").unwrap();
    // (le filtre `header` de wiremock découpe les valeurs à la virgule : vérification directe)
    assert_eq!(
        msg.headers.get("anthropic-beta").unwrap().to_str().unwrap(),
        "server-side-fallback-2026-07-01,thinking-binding-controls-2026-08-01"
    );
    let body: Value = msg.body_json().unwrap();
    assert_eq!(body["model"], "claude-opus-5-5");
    assert!(reqs.iter().all(|r| !r.headers.contains_key("authorization")));
    server.verify().await;

    let st = p.logout().await.unwrap();
    assert!(!st.linked);
    assert!(!file.exists());
}

#[tokio::test]
async fn rejected_beta_feature_is_dropped_and_retried() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let p = Anthropic::with_config(ProviderKind::AnthropicApiKey, AiSettings::default(), config(&server, dir.path()));
    save_key(&p.cfg.store, API_KEY_CREDENTIAL, KEY).unwrap();
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains("\"fallbacks\""))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"type": "error", "error": {
            "type": "invalid_request_error", "message": "fallbacks: this model has no allowed fallback models"}})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
        .expect(2)
        .mount(&server)
        .await;
    let (tx, _rx) = mpsc::unbounded_channel();
    assert_eq!(p.turn(&request(), &tx).await.unwrap().message.text(), "Bonjour");
    // La fonction reste désactivée : le tour suivant part directement sans elle.
    assert_eq!(p.turn(&request(), &tx).await.unwrap().message.text(), "Bonjour");
    let reqs: Vec<Request> = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 3);
    for r in &reqs[1..] {
        let b: Value = r.body_json().unwrap();
        assert!(b.get("fallbacks").is_none());
        assert!(b["thinking"].get("block_binding").is_some());
        assert_eq!(r.headers.get("anthropic-beta").unwrap().to_str().unwrap(), BETA_THINKING_BINDING);
    }
    server.verify().await;

    // Une autre erreur 400 n'est pas réessayée.
    let server = MockServer::start().await;
    let p = Anthropic::with_config(ProviderKind::AnthropicApiKey, AiSettings::default(), config(&server, dir.path()));
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"type": "error", "error": {
            "type": "invalid_request_error", "message": "messages: roles must alternate"}})))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(p.turn(&request(), &tx).await, Err(AiError::Rejected(_))));
    server.verify().await;
}

// ------------------------------------------------------------------ Claude Console (ant factice)

/// Programme `ant` factice : journalise ses arguments, renvoie un jeton différent à chaque appel.
fn fake_ant(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let ant = bin.join("ant");
    std::fs::write(
        &ant,
        r#"#!/bin/sh
d=$(dirname "$0")
printf '%s\n' "$*" >> "$d/calls"
case "$*" in
  "auth print-credentials --access-token")
    [ -f "$d/logged-out" ] && exit 1
    printf 'tok-%s\n' "$(grep -c print-credentials "$d/calls")" ;;
  "auth logout") touch "$d/logged-out" ;;
  *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&ant, std::fs::Permissions::from_mode(0o755)).unwrap();
    ant
}

fn calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("bin/calls")).unwrap_or_default().lines().map(str::to_string).collect()
}

#[tokio::test]
async fn console_uses_ant_token_as_bearer() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let ant = fake_ant(dir.path());
    let mut cfg = config(&server, dir.path());
    cfg.ant_program = None;
    cfg.path_env = Some(dir.path().join("bin").into_os_string());
    let p = Anthropic::with_config(ProviderKind::ClaudeConsole, AiSettings::default(), cfg);
    assert_eq!(p.ant_path().as_deref(), Some(ant.as_path()));

    let ch = p.start_login().await.unwrap();
    assert_eq!(ch.terminal_command.unwrap(), [ant.to_string_lossy().as_ref(), "auth", "login", "--no-browser"]);
    assert!(ch.instructions_fr.contains("navigateur"));
    assert!(matches!(p.complete_login("x").await, Err(AiError::Unsupported(_))));

    let st = p.status().await;
    assert!(st.linked, "{st:?}");
    assert_eq!(st.account_label.as_deref(), Some("Claude Console"));
    assert_eq!(calls(dir.path()), ["auth print-credentials --access-token"]);

    // Premier jeton (en cache) refusé : « ant » est rappelé une fois, puis nouvel essai.
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("authorization", "Bearer tok-1"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(
                json!({"type": "error", "error": {"type": "authentication_error", "message": "expired"}}),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("authorization", "Bearer tok-2"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
        .expect(1)
        .mount(&server)
        .await;
    let (tx, _rx) = mpsc::unbounded_channel();
    assert_eq!(p.turn(&request(), &tx).await.unwrap().message.text(), "Bonjour");
    server.verify().await;
    assert!(server.received_requests().await.unwrap().iter().all(|r| !r.headers.contains_key("x-api-key")));
    assert_eq!(calls(dir.path()).len(), 2);

    // Déconnexion : « ant auth logout », puis plus de jeton.
    let st = p.logout().await.unwrap();
    assert!(!st.linked);
    assert!(calls(dir.path()).contains(&"auth logout".to_string()));
    assert!(matches!(p.turn(&request(), &tx).await, Err(AiError::ReauthRequired(_))));
}

#[tokio::test]
async fn console_without_ant_explains_install() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let p = Anthropic::with_config(ProviderKind::ClaudeConsole, AiSettings::default(), config(&server, dir.path()));
    assert!(p.ant_path().is_none());
    let ch = p.start_login().await.unwrap();
    assert!(ch.terminal_command.is_none());
    assert!(ch.instructions_fr.contains("github.com/anthropics/anthropic-cli/releases"));
    let st = p.status().await;
    assert!(!st.linked);
    assert!(st.detail.unwrap().contains("ant"));
    let (tx, _rx) = mpsc::unbounded_channel();
    assert!(matches!(p.turn(&request(), &tx).await, Err(AiError::NotLinked)));
}
