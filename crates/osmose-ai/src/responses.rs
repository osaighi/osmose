//! Correspondance commune avec l'API OpenAI Responses (ChatGPT et clé API OpenAI).
//!
//! Requête : `store:false`, `stream:true`, historique **complet** dans `input`, `instructions`
//! (jamais d'élément `role: system`), outils `strict` (regroupés dans un namespace pour ChatGPT),
//! aucun champ interdit par « Sign in with ChatGPT » (`background`, `conversation`,
//! `max_output_tokens`, `max_tool_calls`, `metadata`, `moderation`, `multi_agent`, `prompt`,
//! `prompt_cache_retention`, `previous_response_id`, `safety_identifier`, `temperature`,
//! `top_logprobs`, `top_p`, `truncation`, `user`).
//!
//! Éléments `reasoning` : la référence de l'API indique que `encrypted_content` est rempli
//! **par défaut** pour `POST /v1/responses` et qu'il faut le reprendre depuis
//! `response.output_item.done` pour un usage sans état (`store:false`). `include` ne figure pas
//! parmi les champs interdits, mais on ne l'envoie pas (inutile). Choix : on conserve un élément
//! `reasoning` (sous forme de [`Block::Opaque`]) **uniquement** s'il porte un `encrypted_content`
//! non vide, sans `id` ni `status` (un `id` renverrait à un élément non stocké), et on ne le rejoue
//! qu'au même fournisseur. Sans contenu chiffré, l'élément est abandonné.
//!
//! Appels de fonction : l'élément `function_call` porte `call_id`, `name`, `arguments` (texte JSON)
//! et, pour un outil d'un namespace, le champ `namespace`. Ils sont rejoués tels quels
//! (`function_call` sans `id`, avec `namespace`), suivis des `function_call_output`.
//!
//! Succès **uniquement** sur `response.completed` ; `response.failed`, `response.incomplete`,
//! `error` et un flux interrompu sont des échecs.

use std::collections::BTreeMap;

use osmose_proto::assistant::ProviderKind;
use osmose_proto::tools::ToolSpec;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::AiError;
use crate::sse::SseStream;
use crate::types::{Block, Message, Role, StopKind, TurnEvent, TurnOutcome, TurnRequest, Usage};
use crate::util::{clean_code, clean_text};

/// Lien vers la page d'utilisation ChatGPT (limites, accès des applications).
pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";

/// Description (pour le modèle) du namespace d'outils Osmose.
pub const NAMESPACE_DESCRIPTION: &str = "Tools to inspect and manage this Osmose Linux machine (packages, apps, Windows apps through Wine, remote access, settings).";

/// Paramètres de forme de la requête.
#[derive(Debug, Clone, Copy)]
pub struct Flavor<'a> {
    /// Fournisseur (pour filtrer les éléments opaques rejouables).
    pub provider: ProviderKind,
    /// Namespace des outils (`Some("osmose")` pour ChatGPT), `None` = fonctions au premier niveau.
    pub namespace: Option<&'a str>,
}

/// Corps complet de `POST /v1/responses`.
pub fn build_body(model: &str, req: &TurnRequest, flavor: Flavor<'_>) -> Value {
    let mut body = json!({
        "model": model,
        "instructions": req.instructions,
        "input": input_items(&req.messages, flavor),
        "store": false,
        "stream": true,
        "reasoning": {"effort": req.effort.as_str()},
    });
    if !req.tools.is_empty() {
        body["tools"] = Value::Array(tools_value(&req.tools, flavor.namespace));
    }
    body
}

/// Définitions d'outils (mode strict).
pub fn tools_value(tools: &[ToolSpec], namespace: Option<&str>) -> Vec<Value> {
    let fns: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.input_schema,
                "strict": true,
            })
        })
        .collect();
    match namespace {
        Some(ns) => vec![json!({"type": "namespace", "name": ns, "description": NAMESPACE_DESCRIPTION, "tools": fns})],
        None => fns,
    }
}

/// Historique → éléments `input`.
pub fn input_items(messages: &[Message], flavor: Flavor<'_>) -> Vec<Value> {
    let mut items = Vec::new();
    for m in messages {
        match m.role {
            Role::User => {
                // Les sorties d'outils d'abord (elles répondent au tour assistant précédent).
                for b in &m.blocks {
                    if let Block::ToolResult { call_id, content, is_error } = b {
                        let output = if *is_error && !content.starts_with("Error") {
                            format!("Error: {content}")
                        } else {
                            content.clone()
                        };
                        items.push(json!({"type": "function_call_output", "call_id": call_id, "output": output}));
                    }
                }
                let text = m.text();
                if !text.is_empty() {
                    items.push(json!({"type": "message", "role": "user", "content": text}));
                }
            }
            Role::Assistant => {
                let mut text = String::new();
                let flush = |text: &mut String, items: &mut Vec<Value>| {
                    if !text.is_empty() {
                        items.push(json!({"type": "message", "role": "assistant", "content": std::mem::take(text)}));
                    }
                };
                for b in &m.blocks {
                    match b {
                        Block::Text { text: t } => text.push_str(t),
                        Block::ToolCall { id, name, arguments } => {
                            flush(&mut text, &mut items);
                            let mut fc = json!({
                                "type": "function_call",
                                "call_id": id,
                                "name": name,
                                "arguments": arguments.to_string(),
                            });
                            if let Some(ns) = flavor.namespace {
                                fc["namespace"] = json!(ns);
                            }
                            items.push(fc);
                        }
                        Block::Opaque { provider, item }
                            if *provider == flavor.provider && item["type"] == "reasoning" =>
                        {
                            flush(&mut text, &mut items);
                            items.push(item.clone());
                        }
                        _ => {}
                    }
                }
                flush(&mut text, &mut items);
            }
        }
    }
    items
}

fn strip_namespace<'a>(name: &'a str, ns: Option<&str>) -> &'a str {
    match ns {
        Some(ns) => {
            name.strip_prefix(ns).and_then(|r| r.strip_prefix('.').or_else(|| r.strip_prefix("__"))).unwrap_or(name)
        }
        None => name,
    }
}

/// Élément `reasoning` rejouable (sans `id`/`status`), ou `None` sans contenu chiffré.
fn replayable_reasoning(item: &Value) -> Option<Value> {
    let enc = item.get("encrypted_content")?.as_str()?;
    if enc.is_empty() {
        return None;
    }
    Some(json!({
        "type": "reasoning",
        "summary": item.get("summary").cloned().unwrap_or_else(|| json!([])),
        "encrypted_content": enc,
    }))
}

/// Construit le résultat d'un tour à partir des éléments `output`.
pub fn outcome_from_output(output: &[Value], usage: Option<Usage>, flavor: Flavor<'_>) -> TurnOutcome {
    let mut blocks = Vec::new();
    let mut refused = false;
    for item in output {
        match item["type"].as_str().unwrap_or("") {
            "message" => {
                for part in item["content"].as_array().into_iter().flatten() {
                    match part["type"].as_str() {
                        Some("output_text") => {
                            if let Some(t) = part["text"].as_str().filter(|t| !t.is_empty()) {
                                blocks.push(Block::Text { text: t.to_string() });
                            }
                        }
                        Some("refusal") => refused = true,
                        _ => {}
                    }
                }
            }
            "function_call" => {
                let raw = item["arguments"].as_str().unwrap_or("{}");
                let arguments = match serde_json::from_str::<Value>(if raw.trim().is_empty() { "{}" } else { raw }) {
                    Ok(v) => v,
                    // Jamais de texte brut : un objet que la validation stricte refusera.
                    Err(_) => json!({"_invalid_json": clean_text(raw, 2000)}),
                };
                let ns = item["namespace"].as_str().or(flavor.namespace);
                blocks.push(Block::ToolCall {
                    id: item["call_id"].as_str().unwrap_or_default().to_string(),
                    name: strip_namespace(item["name"].as_str().unwrap_or_default(), ns).to_string(),
                    arguments,
                });
            }
            "reasoning" => {
                if let Some(r) = replayable_reasoning(item) {
                    blocks.push(Block::Opaque { provider: flavor.provider, item: r });
                }
            }
            _ => {}
        }
    }
    let has_calls = blocks.iter().any(|b| matches!(b, Block::ToolCall { .. }));
    let stop = if refused && !has_calls {
        StopKind::Refusal(None)
    } else if has_calls {
        StopKind::ToolUse
    } else {
        StopKind::EndTurn
    };
    TurnOutcome { message: Message { role: Role::Assistant, blocks }, stop, usage }
}

fn usage_of(v: &Value) -> Option<Usage> {
    let u = v.get("usage")?;
    Some(Usage {
        input_tokens: u["input_tokens"].as_u64().unwrap_or(0),
        output_tokens: u["output_tokens"].as_u64().unwrap_or(0),
    })
}

/// État de lecture d'un flux Responses.
pub struct StreamState<'a> {
    flavor: Flavor<'a>,
    items: BTreeMap<u64, Value>,
}

impl<'a> StreamState<'a> {
    pub fn new(flavor: Flavor<'a>) -> Self {
        Self { flavor, items: BTreeMap::new() }
    }

    /// Traite un événement ; `Ok(Some(_))` quand la réponse est terminée avec succès.
    pub fn on_event(
        &mut self,
        ev: &Value,
        events: &mpsc::UnboundedSender<TurnEvent>,
    ) -> Result<Option<TurnOutcome>, AiError> {
        match ev["type"].as_str().unwrap_or("") {
            "response.output_text.delta" => {
                if let Some(d) = ev["delta"].as_str().filter(|d| !d.is_empty()) {
                    let _ = events.send(TurnEvent::TextDelta(d.to_string()));
                }
            }
            "response.output_item.done" => {
                let idx = ev["output_index"].as_u64().unwrap_or(self.items.len() as u64);
                self.items.insert(idx, ev["item"].clone());
            }
            "response.completed" => {
                let resp = &ev["response"];
                let output: Vec<Value> = match resp["output"].as_array() {
                    Some(o) if !o.is_empty() => o.clone(),
                    _ => std::mem::take(&mut self.items).into_values().collect(),
                };
                return Ok(Some(outcome_from_output(&output, usage_of(resp), self.flavor)));
            }
            "response.failed" => {
                let err = &ev["response"]["error"];
                return Err(map_error_code(err["code"].as_str(), err["message"].as_str(), err["param"].as_str(), None));
            }
            "response.incomplete" => {
                let reason = ev["response"]["incomplete_details"]["reason"].as_str().unwrap_or("inconnue");
                if reason == "content_filter" {
                    return Ok(Some(TurnOutcome {
                        message: Message { role: Role::Assistant, blocks: Vec::new() },
                        stop: StopKind::Refusal(Some("content_filter".into())),
                        usage: usage_of(&ev["response"]),
                    }));
                }
                return Err(AiError::Protocol(format!("réponse incomplète (raison : {})", clean_code(reason))));
            }
            "error" => {
                return Err(map_error_code(ev["code"].as_str(), ev["message"].as_str(), ev["param"].as_str(), None));
            }
            _ => {}
        }
        Ok(None)
    }
}

/// Lit le flux jusqu'à `response.completed` (seule issue considérée comme un succès).
pub async fn consume_stream(
    sse: &mut SseStream,
    flavor: Flavor<'_>,
    events: &mpsc::UnboundedSender<TurnEvent>,
) -> Result<TurnOutcome, AiError> {
    let mut state = StreamState::new(flavor);
    while let Some(ev) = sse.next_event().await {
        let ev = ev?;
        if ev.data.trim() == "[DONE]" {
            continue;
        }
        let v: Value =
            serde_json::from_str(&ev.data).map_err(|_| AiError::Protocol("événement de flux illisible".into()))?;
        if let Some(outcome) = state.on_event(&v, events)? {
            return Ok(outcome);
        }
    }
    Err(AiError::Network("le flux s'est interrompu avant la fin de la réponse (response.completed absent)".into()))
}

/// Erreur structurée (`error.code`) → message français.
pub fn map_error_code(code: Option<&str>, message: Option<&str>, param: Option<&str>, status: Option<u16>) -> AiError {
    let code = code.map(clean_code).unwrap_or_default();
    let msg = message.map(|m| clean_text(m, 300)).unwrap_or_default();
    let param = param.map(clean_code).filter(|p| !p.is_empty());
    match code.as_str() {
        "subscription_sharing_user_not_eligible" => AiError::Rejected(
            "l'utilisation de votre forfait ChatGPT n'est pas disponible pour ce compte, cet espace de travail ou cette règle d'organisation.".into(),
        ),
        "subscription_sharing_usage_limit_exceeded" => AiError::UsageLimit(format!(
            "la limite d'utilisation de votre forfait ChatGPT pour Osmose est atteinte. Consultez {USAGE_URL} pour voir votre utilisation et gérer l'accès."
        )),
        "subscription_sharing_usage_unavailable" => {
            AiError::Unavailable("impossible de vérifier l'utilisation de votre forfait ChatGPT pour le moment ; réessayez plus tard.".into())
        }
        "subscription_sharing_unsupported_capability" => AiError::Rejected(format!(
            "fonction non prise en charge avec le forfait ChatGPT{}.",
            param.map(|p| format!(" ({p})")).unwrap_or_default()
        )),
        "subscription_sharing_route_not_supported" => AiError::Rejected("point d'accès non pris en charge avec le forfait ChatGPT.".into()),
        "subscription_sharing_invalid_user" => AiError::ReauthRequired("le compte ChatGPT n'a pas pu être validé".into()),
        "chatpass_v2_scope_not_authorized" | "chatpass_v2_invalid_authorization_context" => AiError::Rejected(
            "l'autorisation accordée ne couvre pas cette opération ; reconnectez ChatGPT en autorisant l'utilisation du forfait.".into(),
        ),
        "subscription_sharing_user_unavailable" => {
            AiError::Unavailable("les informations de votre compte ChatGPT sont momentanément indisponibles ; réessayez plus tard.".into())
        }
        c if c.starts_with("subscription_sharing_") => {
            AiError::Rejected(format!("forfait ChatGPT : {c}. Voir {USAGE_URL}"))
        }
        "insufficient_quota" => AiError::UsageLimit("crédit API OpenAI épuisé ; vérifiez la facturation de votre compte.".into()),
        "rate_limit_exceeded" => AiError::UsageLimit("trop de requêtes ; réessayez dans un moment.".into()),
        "context_length_exceeded" => AiError::Rejected("la conversation est trop longue ; commencez-en une nouvelle.".into()),
        "invalid_api_key" => AiError::ReauthRequired("clé API refusée".into()),
        "server_error" | "server_is_overloaded" => AiError::Unavailable(if msg.is_empty() { code.clone() } else { msg }),
        _ => {
            let detail = match (code.is_empty(), msg.is_empty()) {
                (false, false) => format!("{code} : {msg}"),
                (false, true) => code.clone(),
                (true, false) => msg,
                (true, true) => "erreur inconnue".into(),
            };
            match status {
                Some(401) => AiError::ReauthRequired(detail),
                Some(429) => AiError::UsageLimit(detail),
                Some(s) if s >= 500 => AiError::Unavailable(detail),
                _ => AiError::Rejected(detail),
            }
        }
    }
}

/// Réponse HTTP en erreur (avant l'ouverture du flux) → erreur française.
/// Gère les corps `{"error":{code,message,param}}` et `{"detail":"…"}` (admission directe).
pub fn map_http_error(status: u16, body: &str) -> AiError {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let err = &v["error"];
    if err.is_object() {
        return map_error_code(err["code"].as_str(), err["message"].as_str(), err["param"].as_str(), Some(status));
    }
    if let Some(code) = err.as_str() {
        return map_error_code(Some(code), v["error_description"].as_str(), None, Some(status));
    }
    let detail = v["detail"].as_str().map(|d| clean_text(d, 300));
    let with = |base: &str| match &detail {
        Some(d) => format!("{base} ({d})"),
        None => base.to_string(),
    };
    match status {
        401 => AiError::ReauthRequired(with("identité ou autorisation non acceptée (401)")),
        403 => AiError::Rejected(with("accès refusé par une règle du service, par exemple la région (403)")),
        404 => AiError::Rejected(with("ressource ou modèle introuvable (404)")),
        429 => AiError::UsageLimit(with("trop de requêtes (429)")),
        s if s >= 500 => AiError::Unavailable(with(&format!("erreur {s}"))),
        s => AiError::Rejected(with(&format!("erreur {s}"))),
    }
}

/// Envoie la requête et lit le flux. `send` construit la requête (réessayée sur erreur
/// temporaire avant toute réponse exploitable : 500/502/503/504, avec attente bornée).
pub async fn stream_turn(
    send: impl Fn() -> reqwest::RequestBuilder,
    flavor: Flavor<'_>,
    events: &mpsc::UnboundedSender<TurnEvent>,
) -> Result<TurnOutcome, AiError> {
    let resp = crate::util::send_with_retry(send).await?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let body = crate::util::read_body_limited(resp, 64 * 1024).await;
        return Err(map_http_error(status, &body));
    }
    let mut sse = SseStream::from_response(resp);
    consume_stream(&mut sse, flavor, events).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sse::SseParser;
    use crate::types::Effort;

    const NS: Flavor<'static> = Flavor { provider: ProviderKind::Chatgpt, namespace: Some("osmose") };

    fn run_fixture(sse: &str, flavor: Flavor<'_>) -> (Result<TurnOutcome, AiError>, Vec<TurnEvent>) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut parser = SseParser::new();
        let mut state = StreamState::new(flavor);
        let mut result = Err(AiError::Network("fin".into()));
        'outer: for ev in parser.feed(sse.as_bytes()).unwrap() {
            let v: Value = serde_json::from_str(&ev.data).unwrap();
            match state.on_event(&v, &tx) {
                Ok(Some(o)) => {
                    result = Ok(o);
                    break 'outer;
                }
                Ok(None) => {}
                Err(e) => {
                    result = Err(e);
                    break 'outer;
                }
            }
        }
        drop(tx);
        let mut evs = Vec::new();
        while let Ok(e) = rx.try_recv() {
            evs.push(e);
        }
        (result, evs)
    }

    fn sse(events: &[Value]) -> String {
        events.iter().map(|e| format!("event: {}\ndata: {}\n\n", e["type"].as_str().unwrap(), e)).collect()
    }

    #[test]
    fn text_response() {
        let item = json!({"id":"msg_1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Bonjour !","annotations":[]}]});
        let s = sse(&[
            json!({"type":"response.created","response":{"id":"resp_1","status":"in_progress","output":[]}}),
            json!({"type":"response.output_item.added","output_index":0,"item":{"id":"msg_1","type":"message","role":"assistant","content":[]}}),
            json!({"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"content_index":0,"delta":"Bon"}),
            json!({"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"content_index":0,"delta":"jour !"}),
            json!({"type":"response.output_item.done","output_index":0,"item":item}),
            json!({"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[item],"usage":{"input_tokens":12,"output_tokens":3}}}),
        ]);
        let (r, evs) = run_fixture(&s, NS);
        let o = r.unwrap();
        assert_eq!(o.message.text(), "Bonjour !");
        assert_eq!(o.stop, StopKind::EndTurn);
        assert_eq!(o.usage, Some(Usage { input_tokens: 12, output_tokens: 3 }));
        assert_eq!(evs, vec![TurnEvent::TextDelta("Bon".into()), TurnEvent::TextDelta("jour !".into())]);
    }

    #[test]
    fn namespaced_function_call_and_reasoning() {
        let reasoning = json!({"id":"rs_1","type":"reasoning","status":"completed","summary":[],"encrypted_content":"gAAAA-chiffre"});
        let reasoning_plain = json!({"id":"rs_2","type":"reasoning","summary":[]});
        let fc = json!({"id":"fc_1","type":"function_call","status":"completed","call_id":"call_A","namespace":"osmose","name":"install_packages","arguments":"{\"packages\":[\"gimp\"]}"});
        let fc2 =
            json!({"id":"fc_2","type":"function_call","call_id":"call_B","name":"osmose.system_info","arguments":""});
        let s = sse(&[
            json!({"type":"response.output_item.done","output_index":0,"item":reasoning}),
            json!({"type":"response.output_item.done","output_index":1,"item":reasoning_plain}),
            json!({"type":"response.output_item.added","output_index":2,"item":{"type":"function_call","call_id":"call_A","namespace":"osmose","name":"install_packages","arguments":""}}),
            json!({"type":"response.function_call_arguments.delta","output_index":2,"delta":"{\"packages\""}),
            json!({"type":"response.output_item.done","output_index":2,"item":fc}),
            json!({"type":"response.output_item.done","output_index":3,"item":fc2}),
            // `output` vide dans l'événement final : on reprend les éléments accumulés, dans l'ordre.
            json!({"type":"response.completed","response":{"status":"completed","output":[]}}),
        ]);
        let (r, _) = run_fixture(&s, NS);
        let o = r.unwrap();
        assert_eq!(o.stop, StopKind::ToolUse);
        assert_eq!(
            o.message.blocks,
            vec![
                Block::Opaque {
                    provider: ProviderKind::Chatgpt,
                    item: json!({"type":"reasoning","summary":[],"encrypted_content":"gAAAA-chiffre"})
                },
                Block::ToolCall {
                    id: "call_A".into(),
                    name: "install_packages".into(),
                    arguments: json!({"packages":["gimp"]})
                },
                Block::ToolCall { id: "call_B".into(), name: "system_info".into(), arguments: json!({}) },
            ]
        );

        // Rejeu : raisonnement sans id, appels avec namespace, puis sorties d'outils.
        let history = vec![
            Message::user_text("Installe GIMP"),
            o.message.clone(),
            Message {
                role: Role::User,
                blocks: vec![
                    Block::ToolResult { call_id: "call_A".into(), content: "installé".into(), is_error: false },
                    Block::ToolResult { call_id: "call_B".into(), content: "refusé".into(), is_error: true },
                ],
            },
        ];
        let items = input_items(&history, NS);
        assert_eq!(
            items,
            vec![
                json!({"type":"message","role":"user","content":"Installe GIMP"}),
                json!({"type":"reasoning","summary":[],"encrypted_content":"gAAAA-chiffre"}),
                json!({"type":"function_call","call_id":"call_A","name":"install_packages","arguments":"{\"packages\":[\"gimp\"]}","namespace":"osmose"}),
                json!({"type":"function_call","call_id":"call_B","name":"system_info","arguments":"{}","namespace":"osmose"}),
                json!({"type":"function_call_output","call_id":"call_A","output":"installé"}),
                json!({"type":"function_call_output","call_id":"call_B","output":"Error: refusé"}),
            ]
        );
        // Un autre fournisseur ne rejoue pas le raisonnement chiffré de ChatGPT.
        let other = input_items(&history, Flavor { provider: ProviderKind::OpenaiApiKey, namespace: None });
        assert!(other.iter().all(|i| i["type"] != "reasoning"));
        assert!(other.iter().all(|i| i.get("namespace").is_none()));
    }

    #[test]
    fn invalid_arguments_never_become_raw_text() {
        let fc = json!({"type":"function_call","call_id":"c","name":"search_packages","arguments":"{pas du json"});
        let o = outcome_from_output(&[fc], None, NS);
        match &o.message.blocks[0] {
            Block::ToolCall { arguments, .. } => {
                assert!(arguments.is_object() && arguments.get("_invalid_json").is_some())
            }
            b => panic!("{b:?}"),
        }
    }

    #[test]
    fn usage_limit_failure_mid_stream() {
        let s = sse(&[
            json!({"type":"response.output_text.delta","delta":"Je "}),
            json!({"type":"response.failed","response":{"status":"failed","error":{"code":"subscription_sharing_usage_limit_exceeded","message":"limit"}}}),
        ]);
        let (r, _) = run_fixture(&s, NS);
        match r {
            Err(AiError::UsageLimit(m)) => assert!(m.contains(USAGE_URL), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn error_event_and_incomplete() {
        let s = sse(&[
            json!({"type":"error","code":"subscription_sharing_unsupported_capability","message":"x","param":"tools[0]"}),
        ]);
        match run_fixture(&s, NS).0 {
            Err(AiError::Rejected(m)) => assert!(m.contains("tools0")),
            other => panic!("{other:?}"),
        }
        let s = sse(&[
            json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}),
        ]);
        assert!(matches!(run_fixture(&s, NS).0, Err(AiError::Protocol(_))));
        let s =
            sse(&[json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"content_filter"}}})]);
        assert_eq!(run_fixture(&s, NS).0.unwrap().stop, StopKind::Refusal(Some("content_filter".into())));
    }

    #[tokio::test]
    async fn stream_without_completed_is_an_error() {
        let body = sse(&[
            json!({"type":"response.output_text.delta","delta":"Bonjour"}),
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","content":[{"type":"output_text","text":"Bonjour"}]}}),
        ]);
        let chunks: Vec<Result<bytes::Bytes, reqwest::Error>> = vec![Ok(bytes::Bytes::from(body))];
        let mut s = SseStream::new(Box::pin(futures::stream::iter(chunks)));
        let (tx, _rx) = mpsc::unbounded_channel();
        assert!(matches!(consume_stream(&mut s, NS, &tx).await, Err(AiError::Network(_))));
    }

    #[test]
    fn request_body_respects_siwc_restrictions() {
        let req = TurnRequest {
            instructions: "You are Osmose.".into(),
            messages: vec![Message::user_text("Salut")],
            tools: osmose_proto::tools::catalog(),
            effort: Effort::Low,
        };
        let body = build_body("gpt-6.2-sol", &req, NS);
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["instructions"], "You are Osmose.");
        assert_eq!(body["reasoning"]["effort"], "low");
        assert!(body["input"].is_array());
        for forbidden in [
            "background",
            "conversation",
            "max_output_tokens",
            "max_tool_calls",
            "metadata",
            "moderation",
            "multi_agent",
            "prompt",
            "prompt_cache_retention",
            "previous_response_id",
            "safety_identifier",
            "temperature",
            "top_logprobs",
            "top_p",
            "truncation",
            "user",
        ] {
            assert!(body.get(forbidden).is_none(), "{forbidden}");
        }
        assert!(body["input"].as_array().unwrap().iter().all(|i| i["role"] != "system"));
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["type"], "namespace");
        assert_eq!(tools[0]["name"], osmose_proto::tools::TOOL_NAMESPACE);
        let fns = tools[0]["tools"].as_array().unwrap();
        assert_eq!(fns.len(), osmose_proto::tools::catalog().len());
        assert!(fns.iter().all(|f| f["type"] == "function"
            && f["strict"] == true
            && f["parameters"]["additionalProperties"] == false));
        // Sans namespace : fonctions au premier niveau.
        let flat = build_body("m", &req, Flavor { provider: ProviderKind::OpenaiApiKey, namespace: None });
        assert_eq!(flat["tools"][0]["type"], "function");
    }

    #[test]
    fn http_error_shapes() {
        assert!(matches!(map_http_error(401, r#"{"detail":"Unauthorized"}"#), AiError::ReauthRequired(_)));
        assert!(matches!(map_http_error(403, r#"{"detail":"region"}"#), AiError::Rejected(_)));
        assert!(matches!(map_http_error(503, "<html>"), AiError::Unavailable(_)));
        assert!(matches!(
            map_http_error(
                429,
                r#"{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"m","param":null}}"#
            ),
            AiError::UsageLimit(_)
        ));
        assert!(matches!(
            map_http_error(403, r#"{"error":{"code":"subscription_sharing_user_not_eligible","message":"m"}}"#),
            AiError::Rejected(_)
        ));
        assert!(matches!(
            map_http_error(401, r#"{"error":{"code":"subscription_sharing_invalid_user","message":"m"}}"#),
            AiError::ReauthRequired(_)
        ));
        assert!(matches!(
            map_http_error(503, r#"{"error":{"code":"subscription_sharing_user_unavailable"}}"#),
            AiError::Unavailable(_)
        ));
        assert!(matches!(map_http_error(400, r#"{"error":{"message":"bad","code":null}}"#), AiError::Rejected(_)));
    }
}
