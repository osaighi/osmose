//! Messages indépendants du fournisseur.

use osmose_proto::assistant::ProviderKind;
use osmose_proto::tools::ToolSpec;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

/// Bloc de contenu.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
    },
    /// Appel d'outil émis par le modèle. `arguments` est l'objet JSON **parsé** (jamais du texte brut).
    ToolCall {
        id: String,
        name: String,
        arguments: serde_json::Value,
    },
    /// Résultat renvoyé au modèle (déjà expurgé de toute donnée `user_only`).
    ToolResult {
        call_id: String,
        content: String,
        is_error: bool,
    },
    /// Élément propre à un fournisseur, à rejouer **tel quel** dans les tours suivants
    /// (blocs `thinking` d'Anthropic, éléments `reasoning` chiffrés d'OpenAI…).
    /// Ignoré par les autres fournisseurs.
    Opaque {
        provider: ProviderKind,
        item: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub blocks: Vec<Block>,
}

impl Message {
    pub fn user_text(text: impl Into<String>) -> Self {
        Self { role: Role::User, blocks: vec![Block::Text { text: text.into() }] }
    }

    /// Concatène les blocs de texte.
    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    pub fn tool_calls(&self) -> Vec<(&str, &str, &serde_json::Value)> {
        self.blocks
            .iter()
            .filter_map(|b| match b {
                Block::ToolCall { id, name, arguments } => Some((id.as_str(), name.as_str(), arguments)),
                _ => None,
            })
            .collect()
    }
}

/// Niveau d'effort demandé au modèle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    #[default]
    Medium,
    High,
}

impl Effort {
    pub fn parse(s: &str) -> Self {
        match s {
            "low" => Self::Low,
            "high" => Self::High,
            _ => Self::Medium,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Requête d'un tour.
#[derive(Debug, Clone)]
pub struct TurnRequest {
    /// Instructions système (prompt Osmose + résumé du profil).
    pub instructions: String,
    /// Historique complet (les API « sans état » exigent tout le contexte à chaque tour).
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub effort: Effort,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TurnEvent {
    /// Fragment de texte de la réponse.
    TextDelta(String),
    /// Le modèle prépare un appel d'outil (nom), pour un indicateur d'activité.
    ToolCallStarted(String),
    /// Information d'état (ex. « limite d'usage atteinte »), en français.
    Notice(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopKind {
    EndTurn,
    ToolUse,
    MaxTokens,
    /// Refus du modèle (catégorie éventuelle).
    Refusal(Option<String>),
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct TurnOutcome {
    /// Message assistant complet (texte, appels d'outils, éléments opaques).
    pub message: Message,
    pub stop: StopKind,
    pub usage: Option<Usage>,
}
