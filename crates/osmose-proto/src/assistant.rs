//! Types échangés avec `osmosed` (agent IA de session), en JSON sur D-Bus.

use serde::{Deserialize, Serialize};

/// Fournisseur IA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// « Sign in with ChatGPT » (abonnement ChatGPT Plus/Pro), natif.
    Chatgpt,
    /// Abonnement Claude via le binaire Claude Code officiel (Osmose ne touche jamais le jeton).
    ClaudeSubscription,
    /// Compte Claude Console (API à l'usage) via `ant auth login`.
    ClaudeConsole,
    /// Clé API OpenAI.
    OpenaiApiKey,
    /// Clé API Anthropic.
    AnthropicApiKey,
}

impl ProviderKind {
    pub const ALL: [ProviderKind; 5] =
        [Self::Chatgpt, Self::ClaudeSubscription, Self::ClaudeConsole, Self::OpenaiApiKey, Self::AnthropicApiKey];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chatgpt => "chatgpt",
            Self::ClaudeSubscription => "claude_subscription",
            Self::ClaudeConsole => "claude_console",
            Self::OpenaiApiKey => "openai_api_key",
            Self::AnthropicApiKey => "anthropic_api_key",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }

    /// Libellé affiché (règles de marque : pas de nom « Claude Code » dans nos libellés).
    pub fn label_fr(self) -> &'static str {
        match self {
            Self::Chatgpt => "Continuer avec ChatGPT",
            Self::ClaudeSubscription => "Claude (abonnement Pro/Max)",
            Self::ClaudeConsole => "Claude (compte Console, facturation à l'usage)",
            Self::OpenaiApiKey => "Clé API OpenAI",
            Self::AnthropicApiKey => "Clé API Anthropic",
        }
    }
}

/// Début du message `Failed` quand la limite d'utilisation du compte IA est atteinte
/// (`osmose_ai::AiError::UsageLimit`). `osmose-shell` s'en sert pour afficher l'état
/// « Limite d'utilisation atteinte » + « Gérer l'utilisation » (recommandations OpenAI).
pub const USAGE_LIMIT_PREFIX: &str = "Limite d'utilisation atteinte : ";

/// État de la liaison au compte IA.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LinkStatus {
    /// Un compte est lié (identifiants présents et valides ou rafraîchissables).
    pub linked: bool,
    pub provider: Option<ProviderKind>,
    /// Libellé du compte (ex. adresse e-mail masquée « c***@example.com »), jamais de jeton.
    pub account_label: Option<String>,
    /// Détail en français (ex. « Session expirée, reconnectez-vous »).
    pub detail: Option<String>,
}

/// Défi de connexion renvoyé par `StartLogin`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LoginChallenge {
    pub provider: Option<ProviderKind>,
    /// URL à ouvrir dans un navigateur (affichée aussi en QR code).
    pub authorize_url: Option<String>,
    /// Port de l'écoute loopback 127.0.0.1 (ChatGPT), pour le tunnel `ssh -L`.
    pub callback_port: Option<u16>,
    /// L'utilisateur peut coller l'URL de retour (`http://127.0.0.1:…/auth/callback?…`).
    pub accepts_callback_paste: bool,
    /// Commande à lancer dans un terminal (Claude Code / `ant`), si le flux est externe.
    pub terminal_command: Option<Vec<String>>,
    /// Consignes en français.
    pub instructions_fr: String,
}

/// Qui a initié une proposition d'action (pour router la confirmation vers la bonne interface).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalOrigin {
    /// Requête lancée depuis l'assistant graphique.
    Shell,
    /// Requête lancée depuis `osm ask` (le terminal confirme lui-même).
    Cli,
    /// Demande externe (osmose-mcp / Claude Code, osmose-winrun) : l'interface graphique confirme.
    External,
}

/// Proposition d'action soumise à confirmation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolProposal {
    pub request_id: String,
    pub proposal_id: String,
    pub origin: ProposalOrigin,
    /// Nom de l'outil (catalogue).
    pub tool: String,
    /// Invocation typée et validée (JSON de `ToolInvocation`).
    pub invocation: serde_json::Value,
    /// Résumé en français affiché dans le dialogue.
    pub summary_fr: String,
}

/// Réglages IA non secrets (`~/.config/osmose/ai.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub active: Option<ProviderKind>,
    /// Modèle ChatGPT choisi (slug de `GET /v1/models`), sinon le premier listé.
    pub chatgpt_model: Option<String>,
    /// Modèle OpenAI (clé API).
    pub openai_model: String,
    /// Modèle Claude (Console ou clé API).
    pub anthropic_model: String,
    /// Effort par défaut pour l'assistant interactif (`low` | `medium` | `high`).
    pub effort: String,
    /// Effort pour les tâches de fond courtes (diagnostics, classement).
    pub background_effort: String,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            active: None,
            chatgpt_model: None,
            openai_model: "gpt-6.2-sol".into(),
            anthropic_model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            background_effort: "low".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_roundtrip() {
        for p in ProviderKind::ALL {
            assert_eq!(ProviderKind::parse(p.as_str()), Some(p));
            assert_eq!(serde_json::to_string(&p).unwrap(), format!("\"{}\"", p.as_str()));
        }
        for p in ProviderKind::ALL {
            assert!(!p.label_fr().contains("Claude Code"));
        }
    }
}
