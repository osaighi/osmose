//! « Sign in with ChatGPT » — flux pour applications open source (developers.openai.com/siwc).
//!
//! - Identifiant d'hôte `ext_agent_host_id` : `/var/lib/osmose/agent-host-id`, sinon
//!   `~/.config/osmose/agent-host-id` créé une fois (`urn:uuid:<v4>`).
//! - Premier enregistrement : `client_id=dynamic_agent_client` + `agent_name_hint=Osmose` ;
//!   le retour fournit le `client_id` émis (`oaiapp_…`), conservé pour les réautorisations
//!   (avec `id_token_hint` / `login_hint`, sans `agent_name_hint`). Il est conservé dès le retour
//!   validé, avant l'échange du code : si l'échange (`invalid_grant`) ou la vérification de l'ID
//!   token échoue, la tentative suivante réutilise ce client émis au lieu d'en enregistrer un autre.
//! - Trois chemins pour un VPS : retour loopback (direct ou par `ssh -L`), URL de retour collée
//!   ([`Provider::complete_login`]), import d'identifiants ([`ChatGpt::import_credentials`]).
//! - Jetons : rafraîchis ~2 min avant expiration, de façon sérialisée (verrou en mémoire + verrou
//!   de fichier entre processus), jeton de rafraîchissement tournant remplacé avec le reste.
//!   Erreur terminale → jetons effacés, `client_id` conservé.
//! - Déconnexion : révocation du jeton de rafraîchissement (`revocation_endpoint` découvert).
//! - Inférence : `POST /v1/responses` (voir [`crate::responses`]), outils dans le namespace
//!   [`osmose_proto::tools::TOOL_NAMESPACE`].
//!
//! Aucun jeton n'est journalisé ; l'URL d'autorisation (qui peut contenir `id_token_hint`) non plus.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use jsonwebtoken::jwk::JwkSet;
use osmose_proto::assistant::{AiSettings, LinkStatus, LoginChallenge, ProviderKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::JoinHandle;

use crate::creds::CredentialStore;
use crate::oauth::{self, CallbackListener, CallbackParams, IdClaims, IdTokenCheck, IdTokenError, Pkce};
use crate::responses::{self, Flavor};
use crate::types::{TurnEvent, TurnOutcome, TurnRequest};
use crate::util::{clean_code, ct_eq, is_sane_id, mask_email, now_unix, parse_rfc3339, rfc3339_utc};
use crate::{AiError, Provider};

pub const ISSUER: &str = "https://auth.openai.com";
/// Point d'entrée du premier enregistrement (jamais conservé comme `client_id`).
pub const DYNAMIC_CLIENT_ID: &str = "dynamic_agent_client";
/// Portées demandées (identité + utilisation du forfait ChatGPT).
pub const SCOPES: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// Portée indispensable à l'inférence sur le forfait ChatGPT.
pub const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
pub const RESOURCE: &str = "https://api.openai.com/v1";
/// Nom de l'enregistrement dans le [`CredentialStore`].
pub const CREDENTIAL_NAME: &str = "chatgpt";
/// Marge de rafraîchissement avant expiration du jeton d'accès.
pub const REFRESH_MARGIN_SECS: u64 = 120;
/// Durée de validité d'une tentative de connexion.
pub const LOGIN_TTL: Duration = Duration::from_secs(15 * 60);

/// Erreurs de rafraîchissement qui rendent le jeton de rafraîchissement inutilisable.
const TERMINAL_REFRESH_ERRORS: &[&str] = &[
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "refresh_token_reused",
];

/// Points d'accès (remplaçables pour les tests).
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub issuer: String,
    pub authorize: String,
    pub token: String,
    pub jwks: String,
    pub openid_configuration: String,
    /// Base de l'API (`https://api.openai.com/v1`) : `/models`, `/responses`.
    pub api_base: String,
    /// Valeur du paramètre `resource`.
    pub resource: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            issuer: ISSUER.into(),
            authorize: "https://auth.openai.com/api/accounts/authorize".into(),
            token: "https://auth.openai.com/api/accounts/oauth/token".into(),
            jwks: "https://auth.openai.com/.well-known/jwks.json".into(),
            openid_configuration: "https://auth.openai.com/.well-known/openid-configuration".into(),
            api_base: RESOURCE.into(),
            resource: RESOURCE.into(),
        }
    }
}

impl Endpoints {
    /// Tous les points d'accès sous `base` (serveur de test) ; `issuer` = `base`.
    pub fn under(base: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            issuer: base.into(),
            authorize: format!("{base}/api/accounts/authorize"),
            token: format!("{base}/api/accounts/oauth/token"),
            jwks: format!("{base}/.well-known/jwks.json"),
            openid_configuration: format!("{base}/.well-known/openid-configuration"),
            api_base: format!("{base}/v1"),
            resource: RESOURCE.into(),
        }
    }
}

/// Configuration complète (chemins et points d'accès).
#[derive(Debug, Clone)]
pub struct ChatGptConfig {
    pub endpoints: Endpoints,
    pub store: CredentialStore,
    /// Identifiant d'hôte système (`/var/lib/osmose/agent-host-id`).
    pub host_id_file: PathBuf,
    /// Repli utilisateur créé une fois (`~/.config/osmose/agent-host-id`).
    pub host_id_fallback: PathBuf,
    /// Port loopback préféré (1455).
    pub loopback_port: u16,
}

impl ChatGptConfig {
    pub fn user_default() -> Self {
        Self {
            endpoints: Endpoints::default(),
            store: CredentialStore::user_default(),
            host_id_file: PathBuf::from(osmose_proto::paths::AGENT_HOST_ID),
            host_id_fallback: osmose_proto::paths::user_config_dir().join("agent-host-id"),
            loopback_port: oauth::PREFERRED_PORT,
        }
    }
}

/// Enregistrement d'identifiants (format de la documentation « Store credentials in a local file »).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub issuer: String,
    pub subject: String,
    /// `client_id` émis ; vide = aucun enregistrement utilisable (nouvel enregistrement requis).
    pub client_id: String,
    #[serde(default)]
    pub ext_agent_host_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub saved_at: String,
}

impl CredentialRecord {
    /// Expiration du jeton d'accès (secondes Unix) : `saved_at + expires_in`, sinon `exp` lu
    /// (sans vérification, pour la planification seulement) dans le jeton d'accès, sinon 0.
    pub fn access_expires_at(&self) -> u64 {
        if let (Some(saved), Some(exp_in)) = (parse_rfc3339(&self.saved_at), self.expires_in) {
            return saved.saturating_add(exp_in);
        }
        self.access_token
            .as_deref()
            .and_then(|t| jsonwebtoken::dangerous::insecure_decode_claims::<Value>(t).ok())
            .and_then(|c| c["exp"].as_u64())
            .unwrap_or(0)
    }

    pub fn has_plan_scope(&self) -> bool {
        self.scopes.iter().any(|s| s == PLAN_SCOPE)
    }

    pub fn has_tokens(&self) -> bool {
        self.access_token.is_some() || self.refresh_token.is_some()
    }

    fn needs_refresh(&self, now: u64) -> bool {
        self.access_token.is_none() || now.saturating_add(REFRESH_MARGIN_SECS) >= self.access_expires_at()
    }

    /// Efface les jetons d'accès et de rafraîchissement (erreur terminale) en gardant le lien
    /// compte ↔ client et l'ID token (indice `id_token_hint` pour la réautorisation).
    fn clear_tokens(&mut self) {
        self.access_token = None;
        self.refresh_token = None;
        self.expires_in = None;
    }
}

fn split_scopes(s: &str) -> Vec<String> {
    let mut v: Vec<String> = s.split_whitespace().map(str::to_string).collect();
    v.sort();
    v.dedup();
    v
}

/// Modèle proposé par `GET /v1/models` (`visibility == "list"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub slug: String,
    pub display_name: String,
}

/// Format valide d'un `ext_agent_host_id`.
pub fn valid_host_id(s: &str) -> bool {
    if s.len() > 256 {
        return false;
    }
    if let Some(u) = s.strip_prefix("urn:uuid:") {
        return uuid::Uuid::parse_str(u).is_ok() && u.len() == 36;
    }
    if let Some(t) = s.strip_prefix("urn:ietf:params:oauth:jwk-thumbprint:") {
        return !t.is_empty() && t.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b':'));
    }
    if let Some(k) = s.strip_prefix("did:key:") {
        return !k.is_empty() && k.bytes().all(|c| c.is_ascii_alphanumeric());
    }
    false
}

/// Paramètres de l'URL d'autorisation.
#[derive(Debug, Clone)]
pub struct AuthorizeRequest<'a> {
    /// `client_id` émis (réautorisation) ; `None` = premier enregistrement.
    pub client_id: Option<&'a str>,
    pub ext_agent_host_id: &'a str,
    pub redirect_uri: &'a str,
    pub state: &'a str,
    pub nonce: &'a str,
    pub code_challenge: &'a str,
    pub id_token_hint: Option<&'a str>,
    pub login_hint: Option<&'a str>,
    /// Redemander le consentement (après un refus de l'utilisation du forfait).
    pub prompt_consent: bool,
}

/// Construit l'URL d'autorisation (chaque valeur encodée).
pub fn authorize_url(endpoints: &Endpoints, r: &AuthorizeRequest<'_>) -> Result<String, AiError> {
    let mut url =
        url::Url::parse(&endpoints.authorize).map_err(|_| AiError::Internal("URL d'autorisation invalide".into()))?;
    {
        let mut q = url.query_pairs_mut();
        match r.client_id {
            Some(c) => {
                q.append_pair("client_id", c);
            }
            None => {
                q.append_pair("client_id", DYNAMIC_CLIENT_ID);
                q.append_pair("agent_name_hint", osmose_proto::AGENT_NAME_HINT);
            }
        }
        q.append_pair("ext_agent_host_id", r.ext_agent_host_id);
        if r.client_id.is_some() {
            if let Some(h) = r.id_token_hint {
                q.append_pair("id_token_hint", h);
            }
            if let Some(l) = r.login_hint {
                q.append_pair("login_hint", l);
            }
        }
        q.append_pair("response_type", "code");
        q.append_pair("redirect_uri", r.redirect_uri);
        q.append_pair("scope", SCOPES);
        q.append_pair("resource", &endpoints.resource);
        q.append_pair("state", r.state);
        q.append_pair("nonce", r.nonce);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("code_challenge", r.code_challenge);
        if r.prompt_consent {
            q.append_pair("prompt", "consent");
        }
    }
    Ok(url.into())
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

/// Code d'erreur OAuth (`{"error":"…"}`, `{"error":{"code":"…"}}` ou `{"code":"…"}`).
fn oauth_error_code(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let c = v["error"].as_str().or_else(|| v["error"]["code"].as_str()).or_else(|| v["code"].as_str())?;
    Some(clean_code(c))
}

struct PendingLogin {
    attempt: u64,
    state: String,
    nonce: String,
    verifier: String,
    redirect_uri: String,
    host_id: String,
    /// `client_id` émis (réautorisation) ; `None` = nouvel enregistrement.
    client_id: Option<String>,
    expected_subject: Option<String>,
    created: Instant,
    listener: Option<JoinHandle<()>>,
}

/// Issue d'un retour d'autorisation.
enum LoginError {
    /// Réponse étrangère à la tentative (ex. `state` différent) : la tentative continue.
    Retry(AiError),
    /// La tentative est terminée.
    Fatal(AiError),
}

impl LoginError {
    fn into_inner(self) -> AiError {
        match self {
            LoginError::Retry(e) | LoginError::Fatal(e) => e,
        }
    }
}

#[derive(Default)]
struct CredState {
    loaded_mtime: Option<Option<SystemTime>>,
    record: Option<CredentialRecord>,
}

struct Inner {
    settings: AiSettings,
    cfg: ChatGptConfig,
    http: reqwest::Client,
    status_tx: watch::Sender<LinkStatus>,
    /// Verrou des identifiants : sérialise aussi les rafraîchissements dans le processus.
    creds: Mutex<CredState>,
    pending: StdMutex<Option<PendingLogin>>,
    attempts: AtomicU64,
    jwks: Mutex<Option<JwkSet>>,
    models: StdMutex<Option<Vec<ModelInfo>>>,
}

/// Fournisseur « Sign in with ChatGPT ».
pub struct ChatGpt {
    kind: ProviderKind,
    inner: Arc<Inner>,
}

impl ChatGpt {
    pub fn new(settings: AiSettings) -> Self {
        Self::with_config(settings, ChatGptConfig::user_default())
    }

    pub fn with_config(settings: AiSettings, cfg: ChatGptConfig) -> Self {
        let initial = LinkStatus { provider: Some(ProviderKind::Chatgpt), ..LinkStatus::default() };
        let inner = Inner {
            settings,
            cfg,
            http: crate::util::http_client(),
            status_tx: watch::channel(initial).0,
            creds: Mutex::new(CredState::default()),
            pending: StdMutex::new(None),
            attempts: AtomicU64::new(1),
            jwks: Mutex::new(None),
            models: StdMutex::new(None),
        };
        Self { kind: ProviderKind::Chatgpt, inner: Arc::new(inner) }
    }

    /// Importe un enregistrement exporté d'une autre machine (même utilisateur et espace de travail).
    /// L'`ext_agent_host_id` de **cette** machine remplace celui de l'enregistrement.
    pub async fn import_credentials(&self, record: Value) -> Result<LinkStatus, AiError> {
        self.inner.import(record).await
    }

    /// Modèles proposés au compte (`visibility == "list"`, ordre du serveur).
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, AiError> {
        self.inner.list_models().await
    }

    /// Modèle utilisé : `settings.chatgpt_model`, sinon le premier listé.
    pub async fn default_model(&self) -> Result<String, AiError> {
        self.inner.model().await
    }

    /// Supprime l'enregistrement local (jetons et `client_id`) sans révocation distante : la
    /// prochaine connexion refera un premier enregistrement (changement de compte ChatGPT).
    /// À appeler après [`Provider::logout`] pour révoquer d'abord.
    pub async fn forget_registration(&self) -> Result<LinkStatus, AiError> {
        {
            let mut cs = self.inner.creds.lock().await;
            self.inner.persist(&mut cs, None)?;
        }
        *self.inner.models.lock().unwrap() = None;
        let st = self.inner.status_of(None, None);
        self.inner.publish(&st);
        Ok(st)
    }

    /// Identifiant d'hôte de cette machine (créé au besoin dans le repli utilisateur).
    pub fn host_id(&self) -> Result<String, AiError> {
        self.inner.host_id()
    }
}

impl Drop for ChatGpt {
    /// Arrête l'écoute loopback en cours (libère le port) quand le fournisseur est remplacé.
    fn drop(&mut self) {
        if let Ok(mut pending) = self.inner.pending.lock()
            && let Some(h) = pending.take().and_then(|p| p.listener)
        {
            h.abort();
        }
    }
}

impl Inner {
    fn publish(&self, st: &LinkStatus) {
        self.status_tx.send_if_modified(|cur| {
            if cur != st {
                *cur = st.clone();
                true
            } else {
                false
            }
        });
    }

    fn status_of(&self, rec: Option<&CredentialRecord>, detail: Option<String>) -> LinkStatus {
        let mut st = LinkStatus { provider: Some(ProviderKind::Chatgpt), ..LinkStatus::default() };
        let Some(rec) = rec else { return st };
        st.account_label = rec.email.as_deref().map(mask_email);
        if !rec.has_tokens() {
            st.detail = detail.or_else(|| {
                if rec.client_id.is_empty() {
                    None
                } else if rec.subject.is_empty() {
                    // Client émis conservé après un échec de l'échange de code (voir `retain_issued_client`).
                    Some("Connexion à ChatGPT inachevée : recommencez la connexion.".to_string())
                } else {
                    Some("Session terminée : reconnectez-vous à ChatGPT.".to_string())
                }
            });
            return st;
        }
        if !rec.has_plan_scope() {
            st.detail = Some(
                "Connexion établie, mais l'utilisation de votre forfait ChatGPT n'a pas été autorisée. \
                 Reconnectez-vous en l'acceptant, ou choisissez un autre fournisseur (par exemple une clé API)."
                    .into(),
            );
            return st;
        }
        st.linked = rec.refresh_token.is_some() || now_unix() < rec.access_expires_at();
        st.detail = if st.linked { detail } else { Some("Session expirée : reconnectez-vous à ChatGPT.".into()) };
        st
    }

    /// Charge l'enregistrement depuis le disque au premier usage ou s'il a changé (autre processus).
    fn refresh_cache(&self, cs: &mut CredState) {
        let mtime = self.cfg.store.modified(CREDENTIAL_NAME);
        if cs.loaded_mtime == Some(mtime) {
            return;
        }
        cs.record = self.cfg.store.load_json(CREDENTIAL_NAME).and_then(|v| serde_json::from_value(v).ok());
        cs.loaded_mtime = Some(mtime);
    }

    fn persist(&self, cs: &mut CredState, rec: Option<CredentialRecord>) -> Result<(), AiError> {
        match &rec {
            Some(r) => self
                .cfg
                .store
                .save_json(CREDENTIAL_NAME, &serde_json::to_value(r).map_err(|e| AiError::Internal(e.to_string()))?)?,
            None => self.cfg.store.delete(CREDENTIAL_NAME)?,
        }
        cs.record = rec;
        cs.loaded_mtime = Some(self.cfg.store.modified(CREDENTIAL_NAME));
        Ok(())
    }

    async fn snapshot(&self) -> Option<CredentialRecord> {
        let mut cs = self.creds.lock().await;
        self.refresh_cache(&mut cs);
        cs.record.clone()
    }

    async fn current_status(&self) -> LinkStatus {
        let rec = self.snapshot().await;
        let mut detail = None;
        if let Some(r) = &rec
            && r.has_tokens()
            && r.has_plan_scope()
            && r.needs_refresh(now_unix())
            && let Err(e) = self.access_token(None).await
            && !matches!(e, AiError::ReauthRequired(_) | AiError::NotLinked)
        {
            detail = Some(format!("Impossible de renouveler la session pour l'instant ({e})."));
        }
        let rec = self.snapshot().await;
        let st = self.status_of(rec.as_ref(), detail);
        self.publish(&st);
        st
    }

    // ------------------------------------------------------------ identifiant d'hôte

    fn host_id(&self) -> Result<String, AiError> {
        for p in [&self.cfg.host_id_file, &self.cfg.host_id_fallback] {
            if let Ok(s) = fs::read_to_string(p) {
                let s = s.trim();
                if valid_host_id(s) {
                    return Ok(s.to_string());
                }
                if p == &self.cfg.host_id_file {
                    tracing::warn!("identifiant d'hôte système invalide, repli sur le fichier utilisateur");
                }
            }
        }
        let path = &self.cfg.host_id_fallback;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let id = format!("urn:uuid:{}", uuid::Uuid::new_v4());
        match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path) {
            Ok(mut f) => {
                f.write_all(id.as_bytes())?;
                f.sync_all()?;
                Ok(id)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let s = fs::read_to_string(path)?;
                let s = s.trim();
                if valid_host_id(s) {
                    Ok(s.to_string())
                } else {
                    Err(AiError::Internal(format!("identifiant d'hôte invalide dans {}", path.display())))
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    // ------------------------------------------------------------ ID token

    async fn jwks(&self, reload: bool) -> Result<JwkSet, AiError> {
        let mut cache = self.jwks.lock().await;
        if !reload && let Some(j) = cache.as_ref() {
            return Ok(j.clone());
        }
        let j = oauth::fetch_jwks(&self.http, &self.cfg.endpoints.jwks).await?;
        *cache = Some(j.clone());
        Ok(j)
    }

    async fn verify_id(
        &self,
        token: &str,
        client_id: &str,
        nonce: Option<&str>,
        check_exp: bool,
    ) -> Result<IdClaims, AiError> {
        let check = IdTokenCheck { issuer: &self.cfg.endpoints.issuer, client_id, nonce, check_exp };
        let jwks = self.jwks(false).await?;
        match oauth::verify_id_token(token, &jwks, &check) {
            Err(IdTokenError::UnknownKey) => {
                // Rotation de clés : on recharge une fois.
                let jwks = self.jwks(true).await?;
                Ok(oauth::verify_id_token(token, &jwks, &check)?)
            }
            r => Ok(r?),
        }
    }

    // ------------------------------------------------------------ connexion

    async fn start_login(self: &Arc<Self>) -> Result<LoginChallenge, AiError> {
        let host_id = self.host_id()?;
        // Une seule tentative à la fois : l'écoute précédente est arrêtée (libère le port).
        let previous = self.pending.lock().unwrap().take();
        if let Some(h) = previous.and_then(|p| p.listener) {
            h.abort();
            let _ = h.await;
        }
        let listener = CallbackListener::bind(self.cfg.loopback_port).await?;
        let port = listener.port();
        let redirect_uri = listener.redirect_uri();
        let rec = self.snapshot().await;
        let reauth = rec.as_ref().filter(|r| !r.client_id.is_empty());
        let (state, nonce, pkce) = (oauth::random_urlsafe(32), oauth::random_urlsafe(32), Pkce::generate());
        let url = authorize_url(
            &self.cfg.endpoints,
            &AuthorizeRequest {
                client_id: reauth.map(|r| r.client_id.as_str()),
                ext_agent_host_id: &host_id,
                redirect_uri: &redirect_uri,
                state: &state,
                nonce: &nonce,
                code_challenge: &pkce.challenge,
                id_token_hint: reauth.and_then(|r| r.id_token.as_deref()),
                login_hint: reauth.and_then(|r| r.email.as_deref()),
                prompt_consent: reauth.is_some_and(|r| r.has_tokens() && !r.has_plan_scope()),
            },
        )?;
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
        *self.pending.lock().unwrap() = Some(PendingLogin {
            attempt,
            state,
            nonce,
            verifier: pkce.verifier,
            redirect_uri,
            host_id,
            client_id: reauth.map(|r| r.client_id.clone()),
            // Sujet vide : client émis conservé sans identité vérifiée (premier enregistrement
            // interrompu) ; il n'y a pas encore de compte à imposer.
            expected_subject: reauth.map(|r| r.subject.clone()).filter(|s| !s.is_empty()),
            created: Instant::now(),
            listener: None,
        });
        let handle = tokio::spawn(listen(self.clone(), listener, attempt));
        match self.pending.lock().unwrap().as_mut() {
            Some(p) if p.attempt == attempt => p.listener = Some(handle),
            _ => handle.abort(),
        }
        Ok(LoginChallenge {
            provider: Some(ProviderKind::Chatgpt),
            authorize_url: Some(url),
            callback_port: Some(port),
            accepts_callback_paste: true,
            terminal_command: None,
            instructions_fr: format!(
                "Ouvrez ce lien dans un navigateur et connectez-vous à ChatGPT. Si le navigateur est sur cette \
                 machine, la connexion se termine toute seule. Depuis un autre ordinateur : ouvrez d'abord un \
                 tunnel « ssh -L {port}:127.0.0.1:{port} <utilisateur>@<serveur> », ou bien, après la connexion, \
                 copiez l'adresse complète de la page qui ne s'affiche pas (http://127.0.0.1:{port}/auth/callback?…) \
                 et collez-la dans Osmose. Ce lien est valable 15 minutes."
            ),
        })
    }

    /// Traite un retour d'autorisation (loopback : `from_attempt = Some(n)` ; collé : `None`).
    async fn finish_login(&self, params: CallbackParams, from_attempt: Option<u64>) -> Result<LinkStatus, LoginError> {
        use LoginError::{Fatal, Retry};
        let fail = |m: &str| AiError::LoginFailed(m.to_string());
        let pending = {
            let mut guard = self.pending.lock().unwrap();
            let Some(p) = guard.as_ref() else {
                return Err(Fatal(fail("aucune connexion en cours ; recommencez depuis Osmose")));
            };
            if from_attempt.is_some_and(|a| a != p.attempt) {
                return Err(Fatal(fail("cette tentative de connexion a été remplacée par une plus récente")));
            }
            if p.created.elapsed() > LOGIN_TTL {
                if let Some(h) = guard.take().and_then(|p| p.listener)
                    && from_attempt.is_none()
                {
                    h.abort();
                }
                return Err(Fatal(fail("la tentative de connexion a expiré ; recommencez")));
            }
            match &params.state {
                Some(s) if ct_eq(s, &p.state) => {}
                _ => {
                    return Err(Retry(fail(
                        "paramètre « state » invalide : cette réponse ne correspond pas à la connexion en cours",
                    )));
                }
            }
            guard.take().expect("tentative présente")
        };
        if from_attempt.is_none()
            && let Some(h) = &pending.listener
        {
            h.abort();
        }

        if let Some(err) = params.error.as_deref() {
            let code = clean_code(err);
            if matches!(code.as_str(), "invalid_client" | "unauthorized_client") {
                self.forget_registration().await;
            }
            return Err(Fatal(if code == "access_denied" {
                fail(
                    "vous avez refusé l'autorisation. Vous pourrez autoriser Osmose plus tard en recommençant la connexion.",
                )
            } else {
                AiError::LoginFailed(format!("erreur d'autorisation « {code} »"))
            }));
        }

        let client_id = match (&pending.client_id, params.client_id) {
            (None, Some(c)) if c != DYNAMIC_CLIENT_ID && is_sane_id(&c, 256) => c,
            (None, _) => {
                return Err(Fatal(fail("enregistrement incomplet : la réponse ne contient pas de client_id émis")));
            }
            (Some(saved), Some(c)) if c != *saved => {
                return Err(Fatal(fail(
                    "la réponse porte un client_id différent de l'enregistrement de ce compte : rejetée",
                )));
            }
            (Some(saved), _) => saved.clone(),
        };
        let code = params
            .code
            .filter(|c| !c.is_empty() && c.len() < 4096)
            .ok_or_else(|| Fatal(fail("code d'autorisation absent")))?;

        // Nouvel enregistrement : le client émis est conservé **avant** l'échange. Si l'échange
        // (`invalid_grant`…) ou la vérification de l'ID token échoue, la tentative suivante repart
        // de ce client émis au lieu d'enregistrer un nouvel agent dans le compte ChatGPT.
        if pending.client_id.is_none() {
            self.retain_issued_client(&client_id, &pending.host_id).await.map_err(Fatal)?;
        }

        let tok = self.exchange_code(&client_id, &code, &pending).await.map_err(Fatal)?;
        let id_token = tok.id_token.clone().ok_or_else(|| Fatal(fail("ID token absent de la réponse")))?;
        let claims = self.verify_id(&id_token, &client_id, Some(&pending.nonce), true).await.map_err(Fatal)?;
        if let Some(expected) = &pending.expected_subject
            && claims.sub != *expected
        {
            return Err(Fatal(fail("le compte connecté ne correspond pas au compte enregistré pour Osmose")));
        }
        let scopes = tok.scope.as_deref().or(params.scope.as_deref()).map(split_scopes).unwrap_or_default();
        let rec = CredentialRecord {
            email: claims.email,
            issuer: self.cfg.endpoints.issuer.clone(),
            subject: claims.sub,
            client_id,
            ext_agent_host_id: pending.host_id.clone(),
            id_token: Some(id_token),
            access_token: Some(tok.access_token),
            refresh_token: tok.refresh_token,
            token_type: tok.token_type,
            expires_in: tok.expires_in,
            scopes,
            saved_at: rfc3339_utc(now_unix()),
        };
        {
            let mut cs = self.creds.lock().await;
            self.persist(&mut cs, Some(rec.clone())).map_err(Fatal)?;
        }
        *self.models.lock().unwrap() = None;
        let st = self.status_of(Some(&rec), None);
        self.publish(&st);
        Ok(st)
    }

    /// Conserve le `client_id` émis par un premier enregistrement (sans identité ni jeton) pour
    /// que la prochaine autorisation le réutilise (doc SIWC : « start a fresh authorization with
    /// the issued client ID retained for this attempt »). N'écrase jamais un enregistrement
    /// existant qui a déjà un `client_id`.
    async fn retain_issued_client(&self, client_id: &str, host_id: &str) -> Result<(), AiError> {
        let mut cs = self.creds.lock().await;
        self.refresh_cache(&mut cs);
        if cs.record.as_ref().is_some_and(|r| !r.client_id.is_empty()) {
            return Ok(());
        }
        let rec = CredentialRecord {
            email: None,
            issuer: self.cfg.endpoints.issuer.clone(),
            subject: String::new(),
            client_id: client_id.to_string(),
            ext_agent_host_id: host_id.to_string(),
            id_token: None,
            access_token: None,
            refresh_token: None,
            token_type: None,
            expires_in: None,
            scopes: Vec::new(),
            saved_at: rfc3339_utc(now_unix()),
        };
        self.persist(&mut cs, Some(rec))
    }

    async fn exchange_code(&self, client_id: &str, code: &str, p: &PendingLogin) -> Result<TokenResponse, AiError> {
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code),
            ("code_verifier", p.verifier.as_str()),
            ("redirect_uri", p.redirect_uri.as_str()),
            ("resource", self.cfg.endpoints.resource.as_str()),
        ];
        let resp = self.http.post(&self.cfg.endpoints.token).form(&form).send().await?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let body = crate::util::read_body_limited(resp, 16 * 1024).await;
            let code = oauth_error_code(&body).unwrap_or_else(|| format!("HTTP {status}"));
            if code == "invalid_client" {
                self.forget_registration().await;
            }
            return Err(if code == "invalid_grant" {
                AiError::LoginFailed("code d'autorisation expiré ou déjà utilisé ; recommencez la connexion".into())
            } else {
                AiError::LoginFailed(format!("échange du code refusé ({code})"))
            });
        }
        resp.json::<TokenResponse>().await.map_err(|_| AiError::Protocol("réponse du jeton illisible".into()))
    }

    /// Oublie l'enregistrement (client invalide) : la prochaine connexion refera un enregistrement.
    async fn forget_registration(&self) {
        let mut cs = self.creds.lock().await;
        self.refresh_cache(&mut cs);
        if let Some(mut rec) = cs.record.clone() {
            rec.clear_tokens();
            rec.id_token = None;
            rec.client_id.clear();
            let _ = self.persist(&mut cs, Some(rec));
        }
    }

    // ------------------------------------------------------------ jetons

    /// Jeton d'accès valide (rafraîchi si nécessaire). `stale` : jeton refusé par l'API (401)
    /// à remplacer même s'il n'a pas encore expiré.
    async fn access_token(&self, stale: Option<&str>) -> Result<String, AiError> {
        let mut cs = self.creds.lock().await;
        self.refresh_cache(&mut cs);
        let rec = cs.record.clone().filter(|r| r.has_tokens() && !r.client_id.is_empty()).ok_or(AiError::NotLinked)?;
        if !rec.has_plan_scope() {
            return Err(AiError::Rejected(
                "l'utilisation de votre forfait ChatGPT n'a pas été autorisée ; reconnectez-vous en l'acceptant".into(),
            ));
        }
        let usable = |r: &CredentialRecord| {
            !r.needs_refresh(now_unix()) && r.access_token.as_deref().is_some_and(|t| Some(t) != stale)
        };
        if usable(&rec) {
            return Ok(rec.access_token.unwrap_or_default());
        }
        // Verrou entre processus (osmosed, osm…) pendant le rafraîchissement.
        let lock = self.cfg.store.lock_file(CREDENTIAL_NAME)?;
        let lock = tokio::task::spawn_blocking(move || lock.lock().map(|_| lock))
            .await
            .map_err(|e| AiError::Internal(e.to_string()))??;
        // Un autre processus a peut-être déjà rafraîchi.
        cs.loaded_mtime = None;
        self.refresh_cache(&mut cs);
        let mut rec = cs.record.clone().filter(|r| r.has_tokens()).ok_or(AiError::NotLinked)?;
        if usable(&rec) {
            return Ok(rec.access_token.unwrap_or_default());
        }
        let result = self.refresh(&mut cs, &mut rec).await;
        drop(lock);
        result
    }

    async fn refresh(&self, cs: &mut CredState, rec: &mut CredentialRecord) -> Result<String, AiError> {
        let Some(refresh_token) = rec.refresh_token.clone() else {
            return Err(AiError::ReauthRequired("aucun jeton de rafraîchissement".into()));
        };
        let form = [
            ("grant_type", "refresh_token"),
            ("client_id", rec.client_id.as_str()),
            ("refresh_token", refresh_token.as_str()),
            ("resource", self.cfg.endpoints.resource.as_str()),
        ];
        let resp = crate::util::send_with_retry(|| self.http.post(&self.cfg.endpoints.token).form(&form)).await?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let body = crate::util::read_body_limited(resp, 16 * 1024).await;
            let code = oauth_error_code(&body).unwrap_or_default();
            if TERMINAL_REFRESH_ERRORS.contains(&code.as_str()) || code == "invalid_client" {
                rec.clear_tokens();
                if code == "invalid_client" {
                    rec.client_id.clear();
                    rec.id_token = None;
                }
                self.persist(cs, Some(rec.clone()))?;
                let st = self.status_of(Some(rec), Some("Session expirée : reconnectez-vous à ChatGPT.".into()));
                self.publish(&st);
                return Err(AiError::ReauthRequired(format!("renouvellement refusé ({code})")));
            }
            return Err(if status >= 500 {
                AiError::Unavailable(format!("renouvellement de session impossible (HTTP {status})"))
            } else {
                AiError::Rejected(format!(
                    "renouvellement de session refusé ({})",
                    if code.is_empty() { format!("HTTP {status}") } else { code }
                ))
            });
        }
        let tok: TokenResponse =
            resp.json().await.map_err(|_| AiError::Protocol("réponse de renouvellement illisible".into()))?;
        // Remplacement groupé : jeton d'accès, expiration, portées, jeton de rafraîchissement.
        rec.access_token = Some(tok.access_token.clone());
        rec.expires_in = tok.expires_in;
        rec.saved_at = rfc3339_utc(now_unix());
        if let Some(s) = tok.scope.as_deref() {
            rec.scopes = split_scopes(s);
        }
        if let Some(rt) = tok.refresh_token {
            rec.refresh_token = Some(rt);
        }
        if let Some(t) = tok.token_type {
            rec.token_type = Some(t);
        }
        if let Some(id) = tok.id_token {
            match self.verify_id(&id, &rec.client_id, None, true).await {
                Ok(c) if c.sub == rec.subject => rec.id_token = Some(id),
                _ => tracing::warn!("ID token renouvelé non valide : ignoré"),
            }
        }
        self.persist(cs, Some(rec.clone()))?;
        let st = self.status_of(Some(rec), None);
        self.publish(&st);
        Ok(tok.access_token)
    }

    // ------------------------------------------------------------ déconnexion

    async fn revoke(&self, client_id: &str, refresh_token: &str) -> Result<(), AiError> {
        let cfg = oauth::fetch_openid_configuration(&self.http, &self.cfg.endpoints.openid_configuration).await?;
        let endpoint = cfg.revocation_endpoint.ok_or_else(|| AiError::Protocol("revocation_endpoint absent".into()))?;
        // Les jetons ne partent que vers l'émetteur configuré.
        let same_origin = |a: &str, b: &str| match (url::Url::parse(a), url::Url::parse(b)) {
            (Ok(a), Ok(b)) => a.origin() == b.origin(),
            _ => false,
        };
        if !same_origin(&endpoint, &self.cfg.endpoints.issuer) {
            return Err(AiError::Protocol("revocation_endpoint hors de l'émetteur".into()));
        }
        let form = [("token", refresh_token), ("token_type_hint", "refresh_token"), ("client_id", client_id)];
        let resp = crate::util::send_with_retry(|| self.http.post(&endpoint).form(&form)).await?;
        if resp.status().as_u16() == 200 {
            Ok(())
        } else {
            Err(AiError::Rejected(format!("révocation refusée (HTTP {})", resp.status().as_u16())))
        }
    }

    async fn logout(&self) -> Result<LinkStatus, AiError> {
        let previous = self.pending.lock().unwrap().take();
        if let Some(h) = previous.and_then(|p| p.listener) {
            h.abort();
        }
        let mut cs = self.creds.lock().await;
        self.refresh_cache(&mut cs);
        let Some(mut rec) = cs.record.clone() else {
            let st = self.status_of(None, None);
            self.publish(&st);
            return Ok(st);
        };
        let mut detail = None;
        if let Some(rt) = rec.refresh_token.clone().filter(|_| !rec.client_id.is_empty())
            && let Err(e) = self.revoke(&rec.client_id, &rt).await
        {
            tracing::warn!("révocation distante non confirmée : {e}");
            detail = Some(
                "Déconnecté sur cette machine, mais la révocation auprès d'OpenAI n'a pas pu être confirmée. \
                 Vous pouvez retirer l'accès d'Osmose dans les réglages de ChatGPT."
                    .to_string(),
            );
        }
        rec.clear_tokens();
        rec.id_token = None;
        self.persist(&mut cs, Some(rec.clone()))?;
        *self.models.lock().unwrap() = None;
        let st = self.status_of(Some(&rec), detail.or_else(|| Some("Déconnecté.".into())));
        self.publish(&st);
        Ok(st)
    }

    // ------------------------------------------------------------ import

    async fn import(&self, value: Value) -> Result<LinkStatus, AiError> {
        let bad = |m: &str| AiError::LoginFailed(format!("identifiants importés invalides : {m}"));
        let mut rec: CredentialRecord = serde_json::from_value(value).map_err(|_| bad("format inattendu"))?;
        if rec.issuer.trim_end_matches('/') != self.cfg.endpoints.issuer.trim_end_matches('/') {
            return Err(bad("émetteur inattendu"));
        }
        if rec.client_id == DYNAMIC_CLIENT_ID || !is_sane_id(&rec.client_id, 256) {
            return Err(bad("client_id émis absent ou invalide"));
        }
        if rec.subject.trim().is_empty() {
            return Err(bad("sujet absent"));
        }
        if rec.refresh_token.as_deref().is_none_or(str::is_empty)
            && rec.access_token.as_deref().is_none_or(str::is_empty)
        {
            return Err(bad("aucun jeton"));
        }
        if let Some(id) = rec.id_token.clone() {
            // Un indice d'identité importé est souvent expiré : signature, émetteur, audience et sujet suffisent.
            let claims = self.verify_id(&id, &rec.client_id, None, false).await?;
            if claims.sub != rec.subject {
                return Err(bad("l'ID token ne correspond pas au sujet"));
            }
            if rec.email.is_none() {
                rec.email = claims.email;
            }
        }
        rec.ext_agent_host_id = self.host_id()?;
        rec.scopes = split_scopes(&rec.scopes.join(" "));
        {
            let mut cs = self.creds.lock().await;
            self.persist(&mut cs, Some(rec))?;
        }
        *self.models.lock().unwrap() = None;
        Ok(self.current_status().await)
    }

    // ------------------------------------------------------------ modèles et inférence

    async fn list_models(&self) -> Result<Vec<ModelInfo>, AiError> {
        let url = format!("{}/models", self.cfg.endpoints.api_base);
        let mut token = self.access_token(None).await?;
        let mut retried = false;
        let resp = loop {
            let resp = crate::util::send_with_retry(|| self.http.get(&url).bearer_auth(&token)).await?;
            if resp.status().as_u16() == 401 && !retried {
                retried = true;
                token = self.access_token(Some(&token)).await?;
                continue;
            }
            break resp;
        };
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let body = crate::util::read_body_limited(resp, 64 * 1024).await;
            return Err(responses::map_http_error(status, &body));
        }
        let v: Value = resp.json().await.map_err(|_| AiError::Protocol("liste des modèles illisible".into()))?;
        let models: Vec<ModelInfo> = v["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["visibility"] == "list")
            .filter_map(|m| {
                let slug = m["slug"].as_str()?.to_string();
                let display_name = m["display_name"].as_str().unwrap_or(&slug).to_string();
                Some(ModelInfo { slug, display_name })
            })
            .collect();
        *self.models.lock().unwrap() = Some(models.clone());
        Ok(models)
    }

    async fn model(&self) -> Result<String, AiError> {
        if let Some(m) = self.settings.chatgpt_model.as_deref().filter(|m| !m.trim().is_empty()) {
            return Ok(m.trim().to_string());
        }
        let cached = self.models.lock().unwrap().clone();
        let models = match cached {
            Some(m) => m,
            None => self.list_models().await?,
        };
        models
            .into_iter()
            .next()
            .map(|m| m.slug)
            .ok_or_else(|| AiError::Unavailable("aucun modèle disponible pour ce compte".into()))
    }

    async fn turn(&self, req: &TurnRequest, events: &mpsc::UnboundedSender<TurnEvent>) -> Result<TurnOutcome, AiError> {
        let model = self.model().await?;
        let flavor = Flavor { provider: ProviderKind::Chatgpt, namespace: Some(osmose_proto::tools::TOOL_NAMESPACE) };
        let body = responses::build_body(&model, req, flavor);
        let url = format!("{}/responses", self.cfg.endpoints.api_base);
        let mut token = self.access_token(None).await?;
        let mut retried = false;
        loop {
            let resp = crate::util::send_with_retry(|| {
                self.http
                    .post(&url)
                    .bearer_auth(&token)
                    .header(reqwest::header::ACCEPT, "text/event-stream")
                    .json(&body)
            })
            .await?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                let text = crate::util::read_body_limited(resp, 64 * 1024).await;
                let err = responses::map_http_error(status, &text);
                if status == 401 && !retried && matches!(err, AiError::ReauthRequired(_)) {
                    // Jeton refusé : un seul renouvellement puis nouvel essai.
                    retried = true;
                    token = self.access_token(Some(&token)).await?;
                    continue;
                }
                return Err(err);
            }
            let mut sse = crate::sse::SseStream::from_response(resp);
            return responses::consume_stream(&mut sse, flavor, events).await;
        }
    }
}

/// Écoute loopback d'une tentative : se termine au premier retour valide, sur erreur fatale ou
/// après [`LOGIN_TTL`].
async fn listen(inner: Arc<Inner>, mut listener: CallbackListener, attempt: u64) {
    let deadline = tokio::time::sleep(LOGIN_TTL);
    tokio::pin!(deadline);
    loop {
        let accepted = tokio::select! {
            r = listener.accept() => r,
            _ = &mut deadline => break,
        };
        let Ok((reply, params)) = accepted else { break };
        match inner.finish_login(params, Some(attempt)).await {
            Ok(st) if st.linked => {
                reply
                    .send(true, "Osmose est maintenant relié à votre compte ChatGPT. Vous pouvez fermer cet onglet.")
                    .await;
                break;
            }
            Ok(st) => {
                let msg = st.detail.unwrap_or_else(|| "Connexion enregistrée.".into());
                reply.send(true, &msg).await;
                break;
            }
            Err(LoginError::Retry(e)) => reply.send(false, &e.to_string()).await,
            Err(LoginError::Fatal(e)) => {
                reply.send(false, &e.to_string()).await;
                break;
            }
        }
    }
}

#[async_trait]
impl Provider for ChatGpt {
    fn kind(&self) -> ProviderKind {
        self.kind
    }

    async fn status(&self) -> LinkStatus {
        self.inner.current_status().await
    }

    fn status_watch(&self) -> watch::Receiver<LinkStatus> {
        self.inner.status_tx.subscribe()
    }

    async fn start_login(&self) -> Result<LoginChallenge, AiError> {
        self.inner.start_login().await
    }

    async fn complete_login(&self, input: &str) -> Result<LinkStatus, AiError> {
        let params = oauth::parse_pasted_callback(input)?;
        self.inner.finish_login(params, None).await.map_err(LoginError::into_inner)
    }

    async fn logout(&self) -> Result<LinkStatus, AiError> {
        self.inner.logout().await
    }

    async fn turn(&self, req: &TurnRequest, events: &mpsc::UnboundedSender<TurnEvent>) -> Result<TurnOutcome, AiError> {
        self.inner.turn(req, events).await
    }
}

#[cfg(test)]
mod tests;
