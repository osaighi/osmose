//! Fournisseurs IA d'Osmose.
//!
//! API publique **figée** (contrat avec `osmosed` et `osm`) :
//! - [`types`] : messages indépendants du fournisseur ;
//! - [`Provider`] : un fournisseur = connexion + un tour de modèle (`turn`) ;
//! - [`agent::run_agent`] : boucle d'outils générique (appels → [`agent::ToolExecutor`]) ;
//! - [`build_provider`] : fabrique à partir d'un [`ProviderKind`].
//!
//! Fournisseurs :
//! - `chatgpt` : « Sign in with ChatGPT » (OIDC + PKCE, loopback 127.0.0.1, Responses API en SSE,
//!   `store:false`, `stream:true`, outils dans un namespace) ;
//! - `anthropic` : Messages API en HTTP brut, pour Claude Console (`ant auth print-credentials
//!   --access-token` → `Authorization: Bearer`) et pour la clé API Anthropic (`x-api-key`) ;
//! - `openai_key` : Responses API avec clé API OpenAI ;
//! - `claude_code` : pilote le binaire officiel `claude` (non modifié). Osmose ne lit, ne stocke
//!   ni ne relaie **jamais** les identifiants de Claude Code. Ce fournisseur exécute sa propre
//!   boucle d'agent (`external_agent() == true`) : les outils passent par `osmose-mcp`.

pub mod agent;
pub mod anthropic;
pub mod chatgpt;
pub mod claude_code;
pub mod creds;
pub mod error;
pub mod oauth;
pub mod openai_key;
pub mod responses;
pub mod sse;
pub mod types;
pub mod util;

use async_trait::async_trait;
use osmose_proto::assistant::{AiSettings, LinkStatus, LoginChallenge, ProviderKind};
use tokio::sync::{mpsc, watch};

pub use error::AiError;
pub use types::{Block, Effort, Message, Role, StopKind, TurnEvent, TurnOutcome, TurnRequest, Usage};

/// Un fournisseur IA.
#[async_trait]
pub trait Provider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    /// État courant de la liaison (sans appel réseau coûteux ; peut rafraîchir un jeton expiré).
    async fn status(&self) -> LinkStatus;

    /// Flux des changements de statut (ex. connexion terminée par le retour du navigateur).
    fn status_watch(&self) -> watch::Receiver<LinkStatus>;

    /// Démarre une connexion. Pour ChatGPT : génère state/nonce/PKCE, lance l'écoute loopback
    /// (port 1455 sinon un port libre) et renvoie l'URL d'autorisation.
    async fn start_login(&self) -> Result<LoginChallenge, AiError>;

    /// Termine une connexion avec une entrée utilisateur : URL de retour collée (ChatGPT),
    /// clé API (fournisseurs à clé). Les autres fournisseurs renvoient `AiError::Unsupported`.
    async fn complete_login(&self, input: &str) -> Result<LinkStatus, AiError>;

    /// Déconnexion (révocation distante quand le fournisseur la propose) et effacement local.
    async fn logout(&self) -> Result<LinkStatus, AiError>;

    /// Un tour de modèle (un appel API). Les fragments de texte sont envoyés sur `events`
    /// au fil de l'eau ; le message assistant complet est renvoyé dans `TurnOutcome`.
    async fn turn(&self, req: &TurnRequest, events: &mpsc::UnboundedSender<TurnEvent>) -> Result<TurnOutcome, AiError>;

    /// `true` si le fournisseur exécute sa propre boucle d'agent (Claude Code).
    fn external_agent(&self) -> bool {
        false
    }

    /// Pour les fournisseurs à boucle externe : exécute une requête complète.
    /// `session` permet de reprendre une conversation (identifiant propre au fournisseur).
    /// Renvoie le texte final et le nouvel identifiant de session.
    async fn run_external(
        &self,
        _prompt: &str,
        _instructions: &str,
        _session: Option<&str>,
        _events: &mpsc::UnboundedSender<TurnEvent>,
    ) -> Result<(String, Option<String>), AiError> {
        Err(AiError::Unsupported("boucle externe non prise en charge".into()))
    }
}

/// Construit le fournisseur demandé avec les réglages courants.
pub fn build_provider(kind: ProviderKind, settings: &AiSettings) -> Box<dyn Provider> {
    match kind {
        ProviderKind::Chatgpt => Box::new(chatgpt::ChatGpt::new(settings.clone())),
        ProviderKind::ClaudeSubscription => Box::new(claude_code::ClaudeCode::new(settings.clone())),
        ProviderKind::ClaudeConsole => Box::new(anthropic::Anthropic::console(settings.clone())),
        ProviderKind::AnthropicApiKey => Box::new(anthropic::Anthropic::api_key(settings.clone())),
        ProviderKind::OpenaiApiKey => Box::new(openai_key::OpenAiKey::new(settings.clone())),
    }
}
