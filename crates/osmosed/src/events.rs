//! Événements émis par l'agent (traduits en signaux D-Bus, dans l'ordre, par une seule tâche).

use tokio::sync::mpsc;

/// Signal de l'interface `org.osmose.Assistant1`.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Delta { request_id: String, text: String },
    ToolProposal { request_id: String, proposal_json: String },
    ToolActivity { request_id: String, summary: String },
    UserOnly { request_id: String, payload_json: String },
    Done { request_id: String, final_text: String },
    Failed { request_id: String, message: String },
    LinkChanged { status_json: String },
}

impl Event {
    /// Identifiant de requête associé (aucun pour `LinkChanged`).
    pub fn request_id(&self) -> Option<&str> {
        match self {
            Event::Delta { request_id, .. }
            | Event::ToolProposal { request_id, .. }
            | Event::ToolActivity { request_id, .. }
            | Event::UserOnly { request_id, .. }
            | Event::Done { request_id, .. }
            | Event::Failed { request_id, .. } => Some(request_id),
            Event::LinkChanged { .. } => None,
        }
    }
}

/// Émetteur d'événements (l'ordre d'émission est conservé).
pub type EventTx = mpsc::UnboundedSender<Event>;
pub type EventRx = mpsc::UnboundedReceiver<Event>;

pub fn channel() -> (EventTx, EventRx) {
    mpsc::unbounded_channel()
}
