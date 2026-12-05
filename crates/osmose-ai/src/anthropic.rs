//! Messages API d'Anthropic en HTTP brut (`POST /v1/messages`, SSE), pour deux fournisseurs :
//!
//! - **Claude Console** : le jeton vient de `ant auth print-credentials --access-token` (outil
//!   officiel `ant`, qui le renouvelle au besoin) et part en `Authorization: Bearer`. Osmose ne lit
//!   jamais le profil de `ant` sur le disque. Lié = cette commande réussit.
//! - **Clé API Anthropic** : vérifiée par `GET /v1/models`, puis envoyée en `x-api-key`.
//!
//! Requête (version d'API `2026-10-21`) :
//! - `thinking: {type: "adaptive"}` (toujours actif sur les modèles récents ; l'effort est le seul
//!   réglage, `output_config.effort`) et `block_binding.prefix_mismatch_behavior: "drop_block"`
//!   (bêta `thinking-binding-controls-2026-08-01`) : si le préfixe change (instructions mises à
//!   jour entre deux questions), les blocs de réflexion devenus invalides sont ignorés au lieu de
//!   faire échouer la requête ;
//! - `fallbacks: "default"` (bêta `server-side-fallback-2026-07-01`) : en cas de refus d'un
//!   classifieur, l'API relance la même requête sur un modèle de secours ;
//! - outils `strict: true`, `tool_choice: auto` (le choix forcé est refusé par les modèles récents) ;
//!   `eager_input_streaming` n'est **pas** activé : les arguments restent validés par l'API ;
//! - cache : point de cache explicite sur les instructions + cache automatique de fin de conversation ;
//! - aucun paramètre d'échantillonnage (`temperature`, `top_p`, `top_k` : refusés en `2026-10-21`).
//!
//! Si l'API refuse une fonction bêta (400 qui la nomme), la requête est renvoyée sans elle et la
//! fonction reste désactivée pour la suite.
//!
//! Réponse : blocs `thinking` / `redacted_thinking` et blocs `fallback` conservés tels quels
//! ([`Block::Opaque`]) pour être rejoués à l'identique ; règle d'écho après un relais : les blocs
//! `thinking`, `redacted_thinking`, `tool_use` (et tout type inconnu) **avant** le dernier bloc
//! `fallback` sont omis, le bloc `fallback` reste à sa place. Succès uniquement sur `message_stop`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use osmose_proto::assistant::{AiSettings, LinkStatus, LoginChallenge, ProviderKind};
use osmose_proto::tools::ToolSpec;
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc, watch};

use crate::creds::CredentialStore;
use crate::openai_key::{normalize_key, save_key, stored_key};
use crate::sse::SseStream;
use crate::types::{Block, Message, Role, StopKind, TurnEvent, TurnOutcome, TurnRequest, Usage};
use crate::util::{clean_code, clean_text, find_executable};
use crate::{AiError, Provider};

pub const API_BASE: &str = "https://api.anthropic.com";
/// Version d'API envoyée dans `anthropic-version`.
pub const ANTHROPIC_VERSION: &str = "2026-10-21";
pub const BETA_FALLBACK: &str = "server-side-fallback-2026-07-01";
pub const BETA_THINKING_BINDING: &str = "thinking-binding-controls-2026-08-01";
/// Nom de l'enregistrement de la clé API (`{"api_key": …}`).
pub const API_KEY_CREDENTIAL: &str = "anthropic_api_key";
/// Plafond de sortie par tour (réflexion comprise ; la réponse est diffusée en continu).
pub const MAX_TOKENS: u32 = 64_000;
/// Console Anthropic (création de clés, comptes).
pub const CONSOLE_URL: &str = "https://platform.claude.com";
/// Durée de réutilisation d'un jeton fourni par `ant`.
const TOKEN_CACHE: Duration = Duration::from_secs(240);
/// Délai maximal d'une commande `ant`.
const ANT_TIMEOUT: Duration = Duration::from_secs(30);

/// Instructions d'installation de `ant` (affichées en français).
pub const ANT_INSTALL_FR: &str = "L'outil officiel « ant » d'Anthropic n'est pas installé. Téléchargez l'archive \
    ant_<version>_linux_<amd64|arm64>.tar.gz depuis https://github.com/anthropics/anthropic-cli/releases, \
    extrayez le programme « ant » dans /usr/local/bin, puis relancez la connexion Claude Console.";

#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    /// Base de l'API (`https://api.anthropic.com`).
    pub api_base: String,
    pub store: CredentialStore,
    /// Chemin imposé du programme `ant` (tests) ; sinon recherche.
    pub ant_program: Option<PathBuf>,
    /// Valeur de `PATH` pour la recherche de `ant`.
    pub path_env: Option<OsString>,
    pub home: PathBuf,
}

impl AnthropicConfig {
    pub fn user_default() -> Self {
        Self {
            api_base: API_BASE.into(),
            store: CredentialStore::user_default(),
            ant_program: None,
            path_env: std::env::var_os("PATH"),
            home: crate::util::home_dir(),
        }
    }
}

/// Fonctions bêta demandées dans la requête.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Features {
    pub fallbacks: bool,
    pub thinking_binding: bool,
}

impl Features {
    pub fn betas(self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.fallbacks {
            v.push(BETA_FALLBACK);
        }
        if self.thinking_binding {
            v.push(BETA_THINKING_BINDING);
        }
        v
    }
}

enum Auth {
    ApiKey(String),
    Bearer(String),
}

impl Auth {
    fn apply(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            Auth::ApiKey(k) => rb.header("x-api-key", k),
            Auth::Bearer(t) => rb.bearer_auth(t),
        }
    }
}

pub struct Anthropic {
    settings: AiSettings,
    kind: ProviderKind,
    status_tx: watch::Sender<LinkStatus>,
    cfg: AnthropicConfig,
    http: reqwest::Client,
    token: Mutex<Option<(String, Instant)>>,
    no_fallbacks: AtomicBool,
    no_binding: AtomicBool,
}

impl Anthropic {
    pub fn console(settings: AiSettings) -> Self {
        Self::with_config(ProviderKind::ClaudeConsole, settings, AnthropicConfig::user_default())
    }

    pub fn api_key(settings: AiSettings) -> Self {
        Self::with_config(ProviderKind::AnthropicApiKey, settings, AnthropicConfig::user_default())
    }

    /// `kind` : [`ProviderKind::ClaudeConsole`] ou [`ProviderKind::AnthropicApiKey`].
    pub fn with_config(kind: ProviderKind, settings: AiSettings, cfg: AnthropicConfig) -> Self {
        let initial = LinkStatus { provider: Some(kind), ..LinkStatus::default() };
        Self {
            settings,
            kind,
            status_tx: watch::channel(initial).0,
            cfg,
            http: crate::util::http_client(),
            token: Mutex::new(None),
            no_fallbacks: AtomicBool::new(false),
            no_binding: AtomicBool::new(false),
        }
    }

    fn console_mode(&self) -> bool {
        self.kind == ProviderKind::ClaudeConsole
    }

    fn model(&self) -> String {
        let m = self.settings.anthropic_model.trim();
        if m.is_empty() { AiSettings::default().anthropic_model } else { m.to_string() }
    }

    fn features(&self) -> Features {
        Features {
            fallbacks: !self.no_fallbacks.load(Ordering::Relaxed),
            thinking_binding: !self.no_binding.load(Ordering::Relaxed),
        }
    }

    fn publish(&self, st: LinkStatus) -> LinkStatus {
        self.status_tx.send_if_modified(|cur| {
            let changed = *cur != st;
            if changed {
                *cur = st.clone();
            }
            changed
        });
        st
    }

    // ------------------------------------------------------------ ant (Claude Console)

    /// Programme `ant` d'Anthropic (l'outil Java « Apache Ant » porte le même nom : il est écarté).
    pub fn ant_path(&self) -> Option<PathBuf> {
        if let Some(p) = &self.cfg.ant_program {
            return find_executable("ant", None, std::slice::from_ref(p));
        }
        // Emplacement des instructions d'installation d'abord, puis PATH, puis les dossiers usuels.
        let mut candidates = vec![PathBuf::from("/usr/local/bin/ant")];
        if let Some(path) = &self.cfg.path_env {
            candidates.extend(std::env::split_paths(path).filter(|d| d.is_absolute()).map(|d| d.join("ant")));
        }
        candidates.push(self.cfg.home.join(".local/bin/ant"));
        candidates.push(self.cfg.home.join("go/bin/ant"));
        candidates.into_iter().find(|p| {
            let real = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            find_executable("ant", None, std::slice::from_ref(p)).is_some()
                && !real.to_string_lossy().contains("/share/ant/")
        })
    }

    async fn run_ant(&self, ant: &PathBuf, args: &[&str]) -> Result<std::process::Output, AiError> {
        let child = tokio::process::Command::new(ant)
            .args(args)
            // Ces variables prendraient le pas sur le profil de connexion.
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| AiError::Unavailable(format!("impossible de lancer « ant » ({e})")))?;
        match tokio::time::timeout(ANT_TIMEOUT, child.wait_with_output()).await {
            Ok(r) => Ok(r?),
            Err(_) => Err(AiError::Unavailable("« ant » ne répond pas".into())),
        }
    }

    /// Jeton d'accès Claude Console (`force` : ignorer le cache après un 401).
    async fn console_token(&self, force: bool) -> Result<String, AiError> {
        let mut cache = self.token.lock().await;
        if !force
            && let Some((t, at)) = cache.as_ref()
            && at.elapsed() < TOKEN_CACHE
        {
            return Ok(t.clone());
        }
        *cache = None;
        let ant = self.ant_path().ok_or(AiError::NotLinked)?;
        let out = self.run_ant(&ant, &["auth", "print-credentials", "--access-token"]).await?;
        if !out.status.success() {
            return Err(AiError::ReauthRequired("connexion Claude Console absente ou expirée".into()));
        }
        let tok = String::from_utf8(out.stdout).unwrap_or_default().trim().to_string();
        if tok.is_empty() || tok.len() > 16 * 1024 || !tok.bytes().all(|c| c.is_ascii_graphic()) {
            return Err(AiError::Protocol("jeton fourni par « ant » illisible".into()));
        }
        *cache = Some((tok.clone(), Instant::now()));
        Ok(tok)
    }

    async fn auth(&self, force: bool) -> Result<Auth, AiError> {
        if self.console_mode() {
            Ok(Auth::Bearer(self.console_token(force).await?))
        } else {
            stored_key(&self.cfg.store, API_KEY_CREDENTIAL, "sk-ant-").map(Auth::ApiKey).ok_or(AiError::NotLinked)
        }
    }

    async fn compute_status(&self, detail: Option<String>) -> LinkStatus {
        let mut st = LinkStatus { provider: Some(self.kind), detail, ..LinkStatus::default() };
        if self.console_mode() {
            if self.ant_path().is_none() {
                st.detail = Some("L'outil « ant » d'Anthropic n'est pas installé.".into());
            } else {
                match self.console_token(false).await {
                    Ok(_) => {
                        st.linked = true;
                        st.account_label = Some("Claude Console".into());
                    }
                    Err(e) => {
                        if st.detail.is_none() {
                            st.detail = Some(match e {
                                AiError::ReauthRequired(_) | AiError::NotLinked => {
                                    "Non connecté à Claude Console.".to_string()
                                }
                                e => e.to_string(),
                            });
                        }
                    }
                }
            }
        } else if stored_key(&self.cfg.store, API_KEY_CREDENTIAL, "sk-ant-").is_some() {
            st.linked = true;
            st.account_label = Some("Clé API Anthropic".into());
        }
        self.publish(st)
    }

    /// Désactive la fonction bêta nommée par une erreur 400 ; `true` si la requête peut être renvoyée.
    fn disable_rejected_feature(&self, body: &str) -> bool {
        let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let msg = v["error"]["message"].as_str().unwrap_or("").to_ascii_lowercase();
        let f = self.features();
        let mut changed = false;
        if f.fallbacks && msg.contains("fallback") {
            self.no_fallbacks.store(true, Ordering::Relaxed);
            changed = true;
        }
        if f.thinking_binding
            && (msg.contains("block_binding") || msg.contains("prefix_mismatch") || msg.contains("thinking-binding"))
        {
            self.no_binding.store(true, Ordering::Relaxed);
            changed = true;
        }
        if !changed && (f.fallbacks || f.thinking_binding) && msg.contains("anthropic-beta") {
            self.no_fallbacks.store(true, Ordering::Relaxed);
            self.no_binding.store(true, Ordering::Relaxed);
            changed = true;
        }
        if changed {
            tracing::info!("fonction bêta refusée par l'API : requête renvoyée sans elle");
        }
        changed
    }
}

// ---------------------------------------------------------------- requête

fn tools_value(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(
            |t| json!({ "name": t.name, "description": t.description, "input_schema": t.input_schema, "strict": true }),
        )
        .collect()
}

/// Historique → `messages` : rôles alternés (fusion des messages consécutifs), `tool_result` en
/// tête des messages utilisateur, aucun bloc de texte vide, éléments opaques rejoués uniquement
/// pour le même fournisseur.
pub fn messages_value(messages: &[Message], kind: ProviderKind) -> Vec<Value> {
    let mut out: Vec<(Role, Vec<Value>)> = Vec::new();
    for m in messages {
        let mut content = Vec::new();
        match m.role {
            Role::User => {
                for b in &m.blocks {
                    match b {
                        Block::ToolResult { call_id, content: c, is_error } => content.push(json!({
                            "type": "tool_result",
                            "tool_use_id": call_id,
                            "content": if c.trim().is_empty() { "(no output)" } else { c.as_str() },
                            "is_error": is_error,
                        })),
                        Block::Text { text } if !text.trim().is_empty() => {
                            content.push(json!({"type": "text", "text": text}))
                        }
                        _ => {}
                    }
                }
            }
            Role::Assistant => {
                for b in &m.blocks {
                    match b {
                        Block::Text { text } if !text.trim().is_empty() => {
                            content.push(json!({"type": "text", "text": text}))
                        }
                        Block::ToolCall { id, name, arguments } => {
                            let input = if arguments.is_object() { arguments.clone() } else { json!({}) };
                            content.push(json!({"type": "tool_use", "id": id, "name": name, "input": input}));
                        }
                        Block::Opaque { provider, item } if *provider == kind => content.push(item.clone()),
                        _ => {}
                    }
                }
            }
        }
        if content.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some((role, existing)) if *role == m.role => existing.extend(content),
            _ => out.push((m.role, content)),
        }
    }
    // La conversation commence par l'utilisateur.
    while out.first().is_some_and(|(r, _)| *r == Role::Assistant) {
        out.remove(0);
    }
    out.into_iter()
        .map(|(role, mut content)| {
            if role == Role::User {
                // tri stable : les résultats d'outils d'abord
                content.sort_by_key(|b| b["type"] != "tool_result");
            }
            json!({ "role": if role == Role::User { "user" } else { "assistant" }, "content": content })
        })
        .collect()
}

/// Corps complet de `POST /v1/messages`.
pub fn build_body(model: &str, req: &TurnRequest, kind: ProviderKind, features: Features) -> Value {
    let mut thinking = json!({"type": "adaptive"});
    if features.thinking_binding {
        thinking["block_binding"] = json!({"prefix_mismatch_behavior": "drop_block"});
    }
    let mut body = json!({
        "model": model,
        "max_tokens": MAX_TOKENS,
        "stream": true,
        "cache_control": {"type": "ephemeral"},
        "messages": messages_value(&req.messages, kind),
        "thinking": thinking,
        "output_config": {"effort": req.effort.as_str()},
    });
    if !req.instructions.trim().is_empty() {
        body["system"] = json!([{ "type": "text", "text": req.instructions, "cache_control": {"type": "ephemeral"} }]);
    }
    if !req.tools.is_empty() {
        body["tools"] = Value::Array(tools_value(&req.tools));
        body["tool_choice"] = json!({"type": "auto"});
    }
    if features.fallbacks {
        body["fallbacks"] = json!("default");
    }
    body
}

// ---------------------------------------------------------------- erreurs

/// Erreur Anthropic (`error.type`, `error.message`) → erreur française.
pub fn map_error(kind: &str, message: &str, status: Option<u16>) -> AiError {
    let msg = clean_text(message, 300);
    let low = msg.to_ascii_lowercase();
    if low.contains("credit balance") {
        return AiError::UsageLimit(
            "crédit insuffisant sur le compte Anthropic ; ajoutez du crédit dans la console Anthropic.".into(),
        );
    }
    match (clean_code(kind).as_str(), status) {
        ("authentication_error", _) | (_, Some(401)) => {
            AiError::ReauthRequired("identifiants refusés par Anthropic".into())
        }
        ("billing_error", _) | (_, Some(402)) => {
            AiError::UsageLimit("problème de facturation sur le compte Anthropic.".into())
        }
        ("permission_error", _) | (_, Some(403)) => {
            AiError::Rejected(format!("accès refusé pour ces identifiants ({msg})"))
        }
        ("not_found_error", _) | (_, Some(404)) => {
            AiError::Rejected(format!("modèle introuvable ou non disponible pour ce compte ({msg})"))
        }
        ("request_too_large", _) | (_, Some(413)) => {
            AiError::Rejected("la conversation est trop volumineuse ; commencez-en une nouvelle.".into())
        }
        ("rate_limit_error", _) | (_, Some(429)) => {
            AiError::UsageLimit("limite de débit ou plafond de dépenses atteint ; réessayez dans un moment.".into())
        }
        ("overloaded_error", _) | (_, Some(529)) => {
            AiError::Unavailable("service Anthropic surchargé ; réessayez dans un moment.".into())
        }
        ("api_error" | "timeout_error", _) => {
            AiError::Unavailable(if msg.is_empty() { "erreur du service Anthropic".into() } else { msg })
        }
        (_, Some(s)) if s >= 500 => AiError::Unavailable(format!("erreur {s} du service Anthropic")),
        (k, _) => AiError::Rejected(match (k.is_empty(), msg.is_empty()) {
            (_, false) => msg,
            (false, true) => k.to_string(),
            (true, true) => "requête refusée".to_string(),
        }),
    }
}

pub fn map_http_error(status: u16, body: &str) -> AiError {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    map_error(v["error"]["type"].as_str().unwrap_or(""), v["error"]["message"].as_str().unwrap_or(""), Some(status))
}

// ---------------------------------------------------------------- flux

enum Acc {
    Text(String),
    Thinking {
        thinking: String,
        signature: String,
    },
    ToolUse {
        id: String,
        name: String,
        json: String,
        initial: Value,
    },
    /// `redacted_thinking`, `fallback`, types inconnus : conservés tels quels.
    Raw(Value),
}

/// Machine à états des événements SSE de la Messages API.
pub struct MessagesState {
    kind: ProviderKind,
    blocks: BTreeMap<u64, Acc>,
    stop_reason: Option<String>,
    stop_details: Value,
    usage: Usage,
}

impl MessagesState {
    pub fn new(kind: ProviderKind) -> Self {
        Self { kind, blocks: BTreeMap::new(), stop_reason: None, stop_details: Value::Null, usage: Usage::default() }
    }

    pub fn on_event(
        &mut self,
        ev: &Value,
        events: &mpsc::UnboundedSender<TurnEvent>,
    ) -> Result<Option<TurnOutcome>, AiError> {
        match ev["type"].as_str().unwrap_or("") {
            "message_start" => {
                let u = &ev["message"]["usage"];
                self.usage.input_tokens = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
                    .iter()
                    .map(|k| u[k].as_u64().unwrap_or(0))
                    .sum();
                self.usage.output_tokens = u["output_tokens"].as_u64().unwrap_or(0);
            }
            "content_block_start" => {
                let idx = ev["index"].as_u64().ok_or_else(|| AiError::Protocol("index de bloc absent".into()))?;
                let cb = &ev["content_block"];
                let acc = match cb["type"].as_str().unwrap_or("") {
                    "text" => Acc::Text(cb["text"].as_str().unwrap_or("").to_string()),
                    "thinking" => Acc::Thinking {
                        thinking: cb["thinking"].as_str().unwrap_or("").to_string(),
                        signature: cb["signature"].as_str().unwrap_or("").to_string(),
                    },
                    "tool_use" => Acc::ToolUse {
                        id: cb["id"].as_str().unwrap_or("").to_string(),
                        name: cb["name"].as_str().unwrap_or("").to_string(),
                        json: String::new(),
                        initial: cb["input"].clone(),
                    },
                    "fallback" => {
                        let to = cb["to"]["model"].as_str().map(clean_code).unwrap_or_default();
                        let _ = events
                            .send(TurnEvent::Notice(format!("Réponse poursuivie par le modèle de secours {to}.")));
                        Acc::Raw(cb.clone())
                    }
                    _ => Acc::Raw(cb.clone()),
                };
                if let Acc::Text(t) = &acc
                    && !t.is_empty()
                {
                    let _ = events.send(TurnEvent::TextDelta(t.clone()));
                }
                self.blocks.insert(idx, acc);
            }
            "content_block_delta" => {
                let idx = ev["index"].as_u64().unwrap_or(u64::MAX);
                let d = &ev["delta"];
                match (self.blocks.get_mut(&idx), d["type"].as_str().unwrap_or("")) {
                    (Some(Acc::Text(t)), "text_delta") => {
                        let s = d["text"].as_str().unwrap_or("");
                        t.push_str(s);
                        if !s.is_empty() {
                            let _ = events.send(TurnEvent::TextDelta(s.to_string()));
                        }
                    }
                    (Some(Acc::Thinking { thinking, .. }), "thinking_delta") => {
                        thinking.push_str(d["thinking"].as_str().unwrap_or(""))
                    }
                    (Some(Acc::Thinking { signature, .. }), "signature_delta") => {
                        signature.push_str(d["signature"].as_str().unwrap_or(""))
                    }
                    (Some(Acc::ToolUse { json, .. }), "input_json_delta") => {
                        json.push_str(d["partial_json"].as_str().unwrap_or(""))
                    }
                    // citations_delta et autres : sans objet ici.
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(r) = ev["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(r.to_string());
                }
                if !ev["delta"]["stop_details"].is_null() {
                    self.stop_details = ev["delta"]["stop_details"].clone();
                }
                if let Some(o) = ev["usage"]["output_tokens"].as_u64() {
                    self.usage.output_tokens = o;
                }
            }
            "message_stop" => return Ok(Some(self.finish())),
            "error" => {
                let e = &ev["error"];
                return Err(map_error(e["type"].as_str().unwrap_or(""), e["message"].as_str().unwrap_or(""), None));
            }
            // ping, content_block_stop, types futurs
            _ => {}
        }
        Ok(None)
    }

    fn finish(&mut self) -> TurnOutcome {
        let blocks = std::mem::take(&mut self.blocks);
        let last_fallback = blocks
            .iter()
            .filter(|(_, a)| matches!(a, Acc::Raw(v) if v["type"] == "fallback"))
            .map(|(i, _)| *i)
            .next_back();
        let mut out = Vec::new();
        for (idx, acc) in blocks {
            let before_boundary = last_fallback.is_some_and(|f| idx < f);
            match acc {
                Acc::Text(text) => {
                    if !text.is_empty() {
                        out.push(Block::Text { text });
                    }
                }
                Acc::Thinking { thinking, signature } => {
                    if !before_boundary && !signature.is_empty() {
                        out.push(Block::Opaque {
                            provider: self.kind,
                            item: json!({"type": "thinking", "thinking": thinking, "signature": signature}),
                        });
                    }
                }
                Acc::ToolUse { id, name, json, initial } => {
                    if before_boundary {
                        continue;
                    }
                    let arguments = if json.trim().is_empty() {
                        if initial.is_object() { initial } else { json!({}) }
                    } else {
                        serde_json::from_str::<Value>(&json)
                            .ok()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({ "_invalid_json": clean_text(&json, 2000) }))
                    };
                    out.push(Block::ToolCall { id, name, arguments });
                }
                Acc::Raw(v) => {
                    if v["type"] == "fallback" || !before_boundary {
                        out.push(Block::Opaque { provider: self.kind, item: v });
                    }
                }
            }
        }
        let has_calls = out.iter().any(|b| matches!(b, Block::ToolCall { .. }));
        let stop = match self.stop_reason.as_deref() {
            Some("refusal") => StopKind::Refusal(self.stop_details["category"].as_str().map(clean_code)),
            Some("tool_use") => StopKind::ToolUse,
            Some("max_tokens" | "model_context_window_exceeded") => StopKind::MaxTokens,
            Some("end_turn" | "stop_sequence") | None => {
                if has_calls {
                    StopKind::ToolUse
                } else {
                    StopKind::EndTurn
                }
            }
            Some(other) => StopKind::Other(clean_code(other)),
        };
        TurnOutcome { message: Message { role: Role::Assistant, blocks: out }, stop, usage: Some(self.usage) }
    }
}

/// Lit le flux jusqu'à `message_stop` (seule issue considérée comme un succès).
pub async fn consume_stream(
    sse: &mut SseStream,
    kind: ProviderKind,
    events: &mpsc::UnboundedSender<TurnEvent>,
) -> Result<TurnOutcome, AiError> {
    let mut state = MessagesState::new(kind);
    while let Some(ev) = sse.next_event().await {
        let ev = ev?;
        let v: Value =
            serde_json::from_str(&ev.data).map_err(|_| AiError::Protocol("événement de flux illisible".into()))?;
        if let Some(o) = state.on_event(&v, events)? {
            return Ok(o);
        }
    }
    Err(AiError::Network("le flux s'est interrompu avant la fin de la réponse (message_stop absent)".into()))
}

// ---------------------------------------------------------------- fournisseur

#[async_trait]
impl Provider for Anthropic {
    fn kind(&self) -> ProviderKind {
        self.kind
    }

    async fn status(&self) -> LinkStatus {
        self.compute_status(None).await
    }

    fn status_watch(&self) -> watch::Receiver<LinkStatus> {
        self.status_tx.subscribe()
    }

    async fn start_login(&self) -> Result<LoginChallenge, AiError> {
        if !self.console_mode() {
            return Ok(LoginChallenge {
                provider: Some(self.kind),
                authorize_url: Some(CONSOLE_URL.into()),
                callback_port: None,
                accepts_callback_paste: false,
                terminal_command: None,
                instructions_fr: format!(
                    "Créez une clé API dans la console Anthropic ({CONSOLE_URL}, rubrique « API keys »), puis collez-la \
                     dans Osmose. Elle est vérifiée auprès d'Anthropic puis enregistrée uniquement sur cette machine, \
                     dans un fichier privé. Sans clé à gérer : choisissez plutôt « Claude Console »."
                ),
            });
        }
        let Some(ant) = self.ant_path() else {
            return Ok(LoginChallenge {
                provider: Some(self.kind),
                instructions_fr: ANT_INSTALL_FR.into(),
                ..LoginChallenge::default()
            });
        };
        // Un nouveau jeton sera demandé après la connexion.
        *self.token.lock().await = None;
        Ok(LoginChallenge {
            provider: Some(self.kind),
            authorize_url: None,
            callback_port: None,
            accepts_callback_paste: false,
            terminal_command: Some(vec![
                ant.to_string_lossy().into_owned(),
                "auth".into(),
                "login".into(),
                "--no-browser".into(),
            ]),
            instructions_fr: "Un terminal lance « ant auth login --no-browser ». Ouvrez l'adresse affichée dans un \
                navigateur (sur cette machine ou sur votre ordinateur), connectez-vous à votre compte Claude Console, \
                choisissez l'organisation et l'espace de travail, puis collez le code obtenu dans ce terminal. \
                Osmose ne voit jamais ce code ni vos jetons. L'utilisation est facturée à votre organisation \
                Claude Console."
                .into(),
        })
    }

    async fn complete_login(&self, input: &str) -> Result<LinkStatus, AiError> {
        if self.console_mode() {
            return Err(AiError::Unsupported(
                "la connexion Claude Console se termine dans le terminal (ant auth login)".into(),
            ));
        }
        let key = normalize_key(input, "sk-ant-").ok_or_else(|| {
            AiError::LoginFailed(
                "ce texte ne ressemble pas à une clé API Anthropic (elle commence par « sk-ant- »)".into(),
            )
        })?;
        let url = format!("{}/v1/models?limit=1", self.cfg.api_base);
        let resp = crate::util::send_with_retry(|| {
            self.http.get(&url).header("x-api-key", &key).header("anthropic-version", ANTHROPIC_VERSION)
        })
        .await?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let body = crate::util::read_body_limited(resp, 16 * 1024).await;
            return Err(match status {
                401 => AiError::LoginFailed("clé refusée par Anthropic (invalide ou révoquée)".into()),
                403 => AiError::LoginFailed("clé sans accès à l'API".into()),
                _ => map_http_error(status, &body),
            });
        }
        save_key(&self.cfg.store, API_KEY_CREDENTIAL, &key)?;
        Ok(self.compute_status(None).await)
    }

    async fn logout(&self) -> Result<LinkStatus, AiError> {
        if !self.console_mode() {
            self.cfg.store.delete(API_KEY_CREDENTIAL)?;
            return Ok(self
                .compute_status(Some(format!(
                    "Clé effacée de cette machine. Pour la révoquer définitivement, supprimez-la dans la console Anthropic ({CONSOLE_URL})."
                )))
                .await);
        }
        *self.token.lock().await = None;
        let Some(ant) = self.ant_path() else {
            return Ok(self.compute_status(None).await);
        };
        let out = self.run_ant(&ant, &["auth", "logout"]).await?;
        let detail = if out.status.success() {
            "Déconnecté de Claude Console : la connexion de l'outil « ant » de cet utilisateur a été supprimée \
             (elle est partagée avec les autres outils Anthropic de ce compte)."
        } else {
            "La déconnexion de « ant » a échoué ; lancez « ant auth logout » dans un terminal."
        };
        Ok(self.compute_status(Some(detail.into())).await)
    }

    async fn turn(&self, req: &TurnRequest, events: &mpsc::UnboundedSender<TurnEvent>) -> Result<TurnOutcome, AiError> {
        let model = self.model();
        let url = format!("{}/v1/messages", self.cfg.api_base);
        let mut auth = self.auth(false).await?;
        let mut renewed = false;
        let mut feature_retries = 0;
        loop {
            let features = self.features();
            let body = build_body(&model, req, self.kind, features);
            let betas = features.betas().join(",");
            let resp = crate::util::send_with_retry(|| {
                let mut rb = self
                    .http
                    .post(&url)
                    .header("anthropic-version", ANTHROPIC_VERSION)
                    .header(reqwest::header::ACCEPT, "text/event-stream")
                    .json(&body);
                if !betas.is_empty() {
                    rb = rb.header("anthropic-beta", &betas);
                }
                auth.apply(rb)
            })
            .await?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                let text = crate::util::read_body_limited(resp, 64 * 1024).await;
                if status == 401 && self.console_mode() && !renewed {
                    // Jeton refusé : on en redemande un à « ant » (qui le renouvelle), une seule fois.
                    renewed = true;
                    auth = self.auth(true).await?;
                    continue;
                }
                if status == 400 && feature_retries < 2 && self.disable_rejected_feature(&text) {
                    feature_retries += 1;
                    continue;
                }
                return Err(map_http_error(status, &text));
            }
            let mut sse = SseStream::from_response(resp);
            return consume_stream(&mut sse, self.kind, events).await;
        }
    }
}

#[cfg(test)]
mod tests;
