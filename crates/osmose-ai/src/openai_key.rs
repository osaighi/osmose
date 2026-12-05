//! Clé API OpenAI : Responses API (`POST /v1/responses`, SSE), mêmes règles que ChatGPT
//! (`store:false`, historique complet), outils au premier niveau (pas de namespace).
//!
//! La clé est vérifiée par `GET /v1/models` avant d'être enregistrée (fichier `0600`, jamais
//! journalisée, jamais affichée : le libellé du compte n'en contient aucun fragment).

use async_trait::async_trait;
use osmose_proto::assistant::{AiSettings, LinkStatus, LoginChallenge, ProviderKind};
use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::creds::CredentialStore;
use crate::responses::{self, Flavor};
use crate::types::{TurnEvent, TurnOutcome, TurnRequest};
use crate::util::{now_unix, rfc3339_utc};
use crate::{AiError, Provider};

pub const API_BASE: &str = "https://api.openai.com/v1";
/// Nom de l'enregistrement dans le [`CredentialStore`] (`{"api_key": …}`).
pub const CREDENTIAL_NAME: &str = "openai_api_key";
/// Page de gestion des clés.
pub const KEYS_URL: &str = "https://platform.openai.com/api-keys";

/// Vérifie la forme d'une clé collée (sans jamais la recopier dans un message d'erreur).
pub fn normalize_key(input: &str, prefix: &str) -> Option<String> {
    let k = input.trim();
    let ok = k.starts_with(prefix) && (20..=512).contains(&k.len()) && k.bytes().all(|c| c.is_ascii_graphic());
    ok.then(|| k.to_string())
}

/// Préfixe des clés Anthropic (`sk-ant-api03-…`, `sk-ant-admin01-…`), qui commencent aussi par `sk-`.
pub const ANTHROPIC_KEY_PREFIX: &str = "sk-ant-";

/// Clé OpenAI acceptable : forme valide et **pas** une clé Anthropic (elle ne doit jamais partir
/// vers api.openai.com, même pour une simple vérification).
pub fn normalize_openai_key(input: &str) -> Option<String> {
    normalize_key(input, "sk-").filter(|k| !k.starts_with(ANTHROPIC_KEY_PREFIX))
}

/// Lit `{"api_key": …}` depuis le stockage.
pub(crate) fn stored_key(store: &CredentialStore, name: &str, prefix: &str) -> Option<String> {
    store.load_json(name).and_then(|v| v["api_key"].as_str().and_then(|k| normalize_key(k, prefix)))
}

pub(crate) fn save_key(store: &CredentialStore, name: &str, key: &str) -> Result<(), AiError> {
    store.save_json(name, &json!({ "api_key": key, "saved_at": rfc3339_utc(now_unix()) }))?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct OpenAiKeyConfig {
    /// Base de l'API (`https://api.openai.com/v1`).
    pub api_base: String,
    pub store: CredentialStore,
}

impl OpenAiKeyConfig {
    pub fn user_default() -> Self {
        Self { api_base: API_BASE.into(), store: CredentialStore::user_default() }
    }
}

pub struct OpenAiKey {
    settings: AiSettings,
    kind: ProviderKind,
    status_tx: watch::Sender<LinkStatus>,
    cfg: OpenAiKeyConfig,
    http: reqwest::Client,
}

impl OpenAiKey {
    pub fn new(settings: AiSettings) -> Self {
        Self::with_config(settings, OpenAiKeyConfig::user_default())
    }

    pub fn with_config(settings: AiSettings, cfg: OpenAiKeyConfig) -> Self {
        let initial = LinkStatus { provider: Some(ProviderKind::OpenaiApiKey), ..LinkStatus::default() };
        Self {
            settings,
            kind: ProviderKind::OpenaiApiKey,
            status_tx: watch::channel(initial).0,
            cfg,
            http: crate::util::http_client(),
        }
    }

    fn key(&self) -> Option<String> {
        stored_key(&self.cfg.store, CREDENTIAL_NAME, "sk-").filter(|k| !k.starts_with(ANTHROPIC_KEY_PREFIX))
    }

    fn compute_status(&self, detail: Option<String>) -> LinkStatus {
        let linked = self.key().is_some();
        let st = LinkStatus {
            linked,
            provider: Some(self.kind),
            account_label: linked.then(|| "Clé API OpenAI".to_string()),
            detail,
        };
        self.status_tx.send_if_modified(|cur| {
            let changed = *cur != st;
            if changed {
                *cur = st.clone();
            }
            changed
        });
        st
    }

    fn model(&self) -> String {
        let m = self.settings.openai_model.trim();
        if m.is_empty() { AiSettings::default().openai_model } else { m.to_string() }
    }
}

#[async_trait]
impl Provider for OpenAiKey {
    fn kind(&self) -> ProviderKind {
        self.kind
    }

    async fn status(&self) -> LinkStatus {
        self.compute_status(None)
    }

    fn status_watch(&self) -> watch::Receiver<LinkStatus> {
        self.status_tx.subscribe()
    }

    async fn start_login(&self) -> Result<LoginChallenge, AiError> {
        Ok(LoginChallenge {
            provider: Some(self.kind),
            authorize_url: Some(KEYS_URL.into()),
            callback_port: None,
            accepts_callback_paste: false,
            terminal_command: None,
            instructions_fr: format!(
                "Créez une clé API sur {KEYS_URL} (compte OpenAI avec facturation à l'usage), puis collez-la dans \
                 Osmose. Elle est vérifiée auprès d'OpenAI puis enregistrée uniquement sur cette machine, dans un \
                 fichier privé."
            ),
        })
    }

    async fn complete_login(&self, input: &str) -> Result<LinkStatus, AiError> {
        // Vérification locale avant tout appel réseau : une clé Anthropic collée ici par erreur
        // ne doit jamais être envoyée à OpenAI.
        if input.trim().starts_with(ANTHROPIC_KEY_PREFIX) {
            return Err(AiError::LoginFailed(
                "ceci est une clé API Anthropic (« sk-ant-… ») : elle n'a pas été envoyée. Choisissez plutôt le \
                 fournisseur « Clé API Anthropic »."
                    .into(),
            ));
        }
        let key = normalize_openai_key(input).ok_or_else(|| {
            AiError::LoginFailed("ce texte ne ressemble pas à une clé API OpenAI (elle commence par « sk- »)".into())
        })?;
        let url = format!("{}/models", self.cfg.api_base);
        let resp = crate::util::send_with_retry(|| self.http.get(&url).bearer_auth(&key)).await?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let body = crate::util::read_body_limited(resp, 16 * 1024).await;
            return Err(match status {
                401 => AiError::LoginFailed("clé refusée par OpenAI (invalide ou révoquée)".into()),
                403 => AiError::LoginFailed(
                    "clé sans accès à l'API (droits insuffisants ou région non prise en charge)".into(),
                ),
                _ => responses::map_http_error(status, &body),
            });
        }
        save_key(&self.cfg.store, CREDENTIAL_NAME, &key)?;
        Ok(self.compute_status(None))
    }

    async fn logout(&self) -> Result<LinkStatus, AiError> {
        self.cfg.store.delete(CREDENTIAL_NAME)?;
        Ok(self.compute_status(Some(format!(
            "Clé effacée de cette machine. Pour la révoquer définitivement, supprimez-la sur {KEYS_URL}."
        ))))
    }

    async fn turn(&self, req: &TurnRequest, events: &mpsc::UnboundedSender<TurnEvent>) -> Result<TurnOutcome, AiError> {
        let key = self.key().ok_or(AiError::NotLinked)?;
        let flavor = Flavor { provider: self.kind, namespace: None };
        let body = responses::build_body(&self.model(), req, flavor);
        let url = format!("{}/responses", self.cfg.api_base);
        responses::stream_turn(
            || self.http.post(&url).bearer_auth(&key).header(reqwest::header::ACCEPT, "text/event-stream").json(&body),
            flavor,
            events,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use serde_json::Value;
    use wiremock::matchers::{bearer_token, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::types::{Effort, Message};

    const KEY: &str = "sk-proj-0123456789abcdefghijKLMNOP";

    async fn setup() -> (MockServer, tempfile::TempDir, OpenAiKey) {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = OpenAiKeyConfig {
            api_base: format!("{}/v1", server.uri()),
            store: CredentialStore::at(dir.path().join("creds")),
        };
        let p = OpenAiKey::with_config(AiSettings { openai_model: "gpt-test".into(), ..AiSettings::default() }, cfg);
        (server, dir, p)
    }

    #[test]
    fn key_format() {
        assert_eq!(normalize_key(&format!("  {KEY}\n"), "sk-").as_deref(), Some(KEY));
        assert!(normalize_key("sk-court", "sk-").is_none());
        assert!(normalize_key("pk-0123456789abcdefghijKLMNOP", "sk-").is_none());
        assert!(normalize_key("sk-0123456789 abcdefghijKLMNOP", "sk-").is_none());
        assert_eq!(normalize_openai_key(KEY).as_deref(), Some(KEY));
        assert!(normalize_openai_key(ANTHROPIC_KEY).is_none());
    }

    const ANTHROPIC_KEY: &str = "sk-ant-api03-0123456789abcdefghijKLMNOPqrstuv";

    #[tokio::test]
    async fn anthropic_key_is_rejected_before_any_request() {
        let (server, dir, p) = setup().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": []})))
            .mount(&server)
            .await;
        for pasted in [ANTHROPIC_KEY.to_string(), format!("  {ANTHROPIC_KEY}\n")] {
            let e = p.complete_login(&pasted).await.unwrap_err();
            assert!(matches!(&e, AiError::LoginFailed(m) if m.contains("Clé API Anthropic")), "{e:?}");
            assert!(!e.to_string().contains(ANTHROPIC_KEY));
        }
        // Rien n'est parti vers le serveur, rien n'est enregistré.
        assert!(server.received_requests().await.unwrap().is_empty());
        assert!(!dir.path().join("creds/openai_api_key.json").exists());
        assert!(!p.status().await.linked);
        // Une clé Anthropic présente dans le fichier (modifié à la main) n'est jamais utilisée.
        save_key(&p.cfg.store, CREDENTIAL_NAME, ANTHROPIC_KEY).unwrap();
        assert!(!p.status().await.linked);
        let (tx, _rx) = mpsc::unbounded_channel();
        let req = TurnRequest {
            instructions: String::new(),
            messages: vec![Message::user_text("Salut")],
            tools: Vec::new(),
            effort: Effort::Low,
        };
        assert!(matches!(p.turn(&req, &tx).await, Err(AiError::NotLinked)));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn login_validates_then_stores_key() {
        let (server, dir, p) = setup().await;
        assert!(!p.status().await.linked);
        let ch = p.start_login().await.unwrap();
        assert_eq!(ch.authorize_url.as_deref(), Some(KEYS_URL));
        // Forme invalide : aucune requête.
        let e = p.complete_login("bonjour").await.unwrap_err();
        assert!(!e.to_string().contains("bonjour"));
        assert!(server.received_requests().await.unwrap().is_empty());
        // Clé refusée : rien n'est enregistré, la clé n'apparaît pas dans l'erreur.
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({"error": {"code": "invalid_api_key", "message": "Incorrect API key provided: sk-proj-****MNOP"}})))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let e = p.complete_login(KEY).await.unwrap_err();
        assert!(matches!(e, AiError::LoginFailed(_)));
        assert!(!e.to_string().contains(KEY));
        assert!(!p.status().await.linked);
        // Clé acceptée.
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(bearer_token(KEY))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": []})))
            .mount(&server)
            .await;
        let mut rx = p.status_watch();
        let st = p.complete_login(KEY).await.unwrap();
        assert!(st.linked);
        assert_eq!(st.account_label.as_deref(), Some("Clé API OpenAI"));
        assert!(rx.has_changed().unwrap() && rx.borrow_and_update().linked);
        let file = dir.path().join("creds/openai_api_key.json");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        // Déconnexion : fichier supprimé, indication de révocation.
        let st = p.logout().await.unwrap();
        assert!(!st.linked);
        assert!(st.detail.unwrap().contains(KEYS_URL));
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn turn_uses_flat_tools_and_streams() {
        let (server, _dir, p) = setup().await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let req = TurnRequest {
            instructions: "You are Osmose.".into(),
            messages: vec![Message::user_text("Salut")],
            tools: osmose_proto::tools::catalog().into_iter().take(1).collect(),
            effort: Effort::High,
        };
        assert!(matches!(p.turn(&req, &tx).await, Err(AiError::NotLinked)));
        save_key(&p.cfg.store, CREDENTIAL_NAME, KEY).unwrap();
        let sse = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"Oui\"}\n\n\
                   event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Oui\"}]}]}}\n\n";
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .and(bearer_token(KEY))
            .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
            .expect(1)
            .mount(&server)
            .await;
        let out = p.turn(&req, &tx).await.unwrap();
        assert_eq!(out.message.text(), "Oui");
        assert_eq!(rx.try_recv().unwrap(), TurnEvent::TextDelta("Oui".into()));
        let body: Value = server.received_requests().await.unwrap()[0].body_json().unwrap();
        assert_eq!(body["model"], "gpt-test");
        assert_eq!(body["store"], false);
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["strict"], true);
        assert_eq!(body["reasoning"]["effort"], "high");
    }
}
