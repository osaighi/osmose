//! Boucle d'outils générique (fournisseurs à boucle interne).
//!
//! API figée : `ToolExecutor`, `ToolOutput`, `AgentRun`, `run_agent`.

use async_trait::async_trait;
use futures::future::join_all;
use tokio::sync::mpsc;

use crate::types::{Block, Message, Role, StopKind, TurnEvent, TurnRequest};
use crate::{AiError, Provider};

/// Résultat d'un outil, tel qu'il sera renvoyé au modèle (déjà expurgé).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
}

/// Exécute les appels d'outils du modèle (validation, confirmation, exécution).
/// Implémenté par `osmosed`.
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn call(&self, call_id: &str, name: &str, arguments: &serde_json::Value) -> ToolOutput;
}

/// Résultat d'une exécution complète.
#[derive(Debug, Clone)]
pub struct AgentRun {
    /// Messages ajoutés à l'historique (assistant + résultats d'outils), dans l'ordre.
    pub appended: Vec<Message>,
    /// Texte final de l'assistant.
    pub final_text: String,
}

/// Nombre maximal de tours modèle par requête utilisateur.
pub const MAX_STEPS: usize = 12;

/// Message final quand le modèle refuse (catégorie éventuelle de `stop_details`).
pub fn refusal_message(category: Option<&str>) -> String {
    match category {
        Some(c) if !c.is_empty() => format!(
            "Le modèle a refusé de traiter cette demande (catégorie : {}). Reformulez-la ou essayez une autre approche.",
            crate::util::clean_code(c)
        ),
        _ => "Le modèle a refusé de traiter cette demande. Reformulez-la ou essayez une autre approche.".to_string(),
    }
}

/// Message final quand la limite d'étapes est atteinte.
pub fn max_steps_message() -> String {
    format!(
        "J'ai atteint la limite de {MAX_STEPS} étapes pour cette demande sans terminer. \
         Dites-moi si je dois continuer ou précisez ce que vous souhaitez."
    )
}

/// Message final quand la réponse a été tronquée pendant un appel d'outil (rien n'est exécuté).
pub fn truncated_message() -> String {
    "Ma réponse a été tronquée avant la fin d'un appel d'outil : aucune action n'a été exécutée. \
     Reformulez la demande en plus petites étapes."
        .to_string()
}

fn assistant_text(text: String) -> Message {
    Message { role: Role::Assistant, blocks: vec![Block::Text { text }] }
}

/// Exécute la boucle : tour modèle → appels d'outils (en parallèle, résultats renvoyés
/// ensemble dans **un seul** message) → tour suivant, jusqu'à une réponse sans appel d'outil,
/// un refus, ou `MAX_STEPS`.
///
/// - Un refus (`StopKind::Refusal`) n'exécute **aucun** outil du tour (un refus peut couper un
///   appel en cours) ; un message français est renvoyé et ajouté à l'historique.
/// - Une réponse tronquée (`MaxTokens`) contenant des appels d'outils n'est pas exécutée.
/// - `TurnEvent::ToolCallStarted(nom)` est émis pour chaque appel juste avant son exécution
///   (les fournisseurs ne l'émettent pas eux-mêmes).
pub async fn run_agent(
    provider: &dyn Provider,
    mut request: TurnRequest,
    executor: &dyn ToolExecutor,
    events: &mpsc::UnboundedSender<TurnEvent>,
) -> Result<AgentRun, AiError> {
    let mut appended: Vec<Message> = Vec::new();
    for _ in 0..MAX_STEPS {
        let outcome = provider.turn(&request, events).await?;
        let message = outcome.message;
        if let StopKind::Refusal(category) = &outcome.stop {
            let text = refusal_message(category.as_deref());
            appended.push(assistant_text(text.clone()));
            return Ok(AgentRun { appended, final_text: text });
        }
        let calls: Vec<(String, String, serde_json::Value)> = message
            .tool_calls()
            .into_iter()
            .map(|(id, name, args)| (id.to_string(), name.to_string(), args.clone()))
            .collect();
        if calls.is_empty() {
            let final_text = message.text();
            appended.push(message);
            return Ok(AgentRun { appended, final_text });
        }
        if outcome.stop == StopKind::MaxTokens {
            // Arguments potentiellement incomplets : on n'exécute rien et on garde un historique valide
            // (pas d'appel d'outil sans résultat).
            let mut text = message.text();
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&truncated_message());
            appended.push(assistant_text(text.clone()));
            return Ok(AgentRun { appended, final_text: text });
        }
        for (_, name, _) in &calls {
            let _ = events.send(TurnEvent::ToolCallStarted(name.clone()));
        }
        let outputs = join_all(calls.iter().map(|(id, name, args)| executor.call(id, name, args))).await;
        let results = Message {
            role: Role::User,
            blocks: calls
                .iter()
                .zip(outputs)
                .map(|((id, _, _), out)| Block::ToolResult {
                    call_id: id.clone(),
                    content: out.content,
                    is_error: out.is_error,
                })
                .collect(),
        };
        request.messages.push(message.clone());
        request.messages.push(results.clone());
        appended.push(message);
        appended.push(results);
    }
    let text = max_steps_message();
    appended.push(assistant_text(text.clone()));
    Ok(AgentRun { appended, final_text: text })
}

#[cfg(test)]
mod tests;
