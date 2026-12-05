//! Liens avec la session : notifications (`org.osmose.Shell1`), diagnostic IA et
//! installation de Wine (`org.osmose.Assistant1`).

use std::time::{Duration, Instant};

use osmose_proto::broker::{ActionResult, BrokerAction};
use osmose_proto::dbus::{AssistantProxy, SHELL_BUS_NAME, ShellProxy};
use osmose_proto::tools::ToolInvocation;

/// Délai maximal d'un appel D-Bus (l'installation de Wine peut être longue).
pub const METHOD_TIMEOUT: Duration = Duration::from_secs(45 * 60);
/// `RequestConfirmation` répond `""` aussi bien sur refus qu'après son délai (5 min côté
/// osmosed) : une réponse vide aussi tardive est comptée comme « sans réponse ».
pub const CONFIRMATION_TIMEOUT_HINT: Duration = Duration::from_secs(4 * 60 + 30);

/// Résultat d'une demande d'installation de Wine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed(String),
    Refused,
    /// Personne n'a répondu à la demande de confirmation dans le délai.
    TimedOut,
    Failed(String),
    /// L'agent Osmose n'est pas joignable.
    Unavailable,
}

/// Jeton vide renvoyé par `RequestConfirmation` après `elapsed` : refus ou délai dépassé.
pub fn empty_token_outcome(elapsed: Duration) -> InstallOutcome {
    if elapsed >= CONFIRMATION_TIMEOUT_HINT { InstallOutcome::TimedOut } else { InstallOutcome::Refused }
}

/// Issue d'un diagnostic demandé à l'assistant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Diagnosis {
    /// Réponse finale (français, rédigée par l'IA).
    Done(String),
    /// La requête a échoué (message français de l'agent).
    Failed(String),
    /// Pas de réponse dans le délai imparti.
    TimedOut,
    /// Plus de liaison avec l'agent.
    Unavailable,
}

/// Opérations de session utilisées par le lanceur (remplaçables dans les tests).
#[allow(async_fn_in_trait)]
pub trait Desktop {
    async fn notify(&self, title: &str, body: &str);
    /// Une interface graphique Osmose (`org.osmose.Shell1`) est-elle là pour afficher une
    /// demande de confirmation ? (Sans elle, `RequestConfirmation` attendrait pour rien.)
    async fn can_confirm(&self) -> bool;
    /// Message d'avancement pour la personne qui a lancé le programme (terminal).
    fn progress(&self, msg: &str);
    /// Lance un diagnostic ; renvoie l'identifiant de requête.
    async fn ask(&self, conversation_id: &str, prompt: &str) -> Result<String, String>;
    /// Attend la fin de la requête `request_id` lancée par [`Desktop::ask`].
    async fn follow(&self, request_id: &str, timeout: Duration) -> Diagnosis;
    async fn install_wine(&self) -> InstallOutcome;
}

/// JSON de l'invocation `install_wine` (doit être identique pour la confirmation et l'exécution).
pub fn install_wine_invocation() -> String {
    serde_json::to_string(&ToolInvocation::Broker(BrokerAction::WineInstall {})).expect("invocation sérialisable")
}

/// Implémentation sur le bus de session.
pub struct DbusDesktop {
    conn: Option<zbus::Connection>,
    /// Signaux de l'agent, écoutés **avant** `Ask` pour ne pas manquer une réponse rapide.
    signals: tokio::sync::Mutex<Option<zbus::proxy::SignalStream<'static>>>,
}

impl DbusDesktop {
    pub async fn connect() -> Self {
        let conn = zbus::connection::Builder::session().method_timeout(METHOD_TIMEOUT).build().await.ok();
        Self { conn, signals: tokio::sync::Mutex::new(None) }
    }

    async fn assistant(&self) -> Option<AssistantProxy<'_>> {
        AssistantProxy::new(self.conn.as_ref()?).await.ok()
    }
}

impl Desktop for DbusDesktop {
    async fn notify(&self, title: &str, body: &str) {
        let Some(conn) = &self.conn else { return };
        if let Ok(shell) = ShellProxy::new(conn).await {
            let _ = shell.notify(title, body).await;
        }
    }

    async fn can_confirm(&self) -> bool {
        let Some(conn) = &self.conn else { return false };
        let check = async {
            let dbus = zbus::fdo::DBusProxy::new(conn).await?;
            let name = zbus::names::BusName::try_from(SHELL_BUS_NAME)?;
            dbus.name_has_owner(name).await.map_err(zbus::Error::from)
        };
        matches!(tokio::time::timeout(Duration::from_secs(5), check).await, Ok(Ok(true)))
    }

    fn progress(&self, msg: &str) {
        eprintln!("osmose-winrun : {msg}");
    }

    async fn ask(&self, conversation_id: &str, prompt: &str) -> Result<String, String> {
        let a = self.assistant().await.ok_or_else(|| "agent Osmose injoignable".to_string())?;
        if let Ok(stream) = a.inner().receive_all_signals().await {
            *self.signals.lock().await = Some(stream);
        }
        a.ask(conversation_id, prompt, "shell").await.map_err(|e| e.to_string())
    }

    async fn follow(&self, request_id: &str, timeout: Duration) -> Diagnosis {
        use futures::StreamExt;
        let mut guard = self.signals.lock().await;
        let Some(stream) = guard.as_mut() else {
            return Diagnosis::Unavailable;
        };
        let wait = async {
            while let Some(msg) = stream.next().await {
                let header = msg.header();
                let Some(member) = header.member() else {
                    continue;
                };
                let (member, body) = (member.as_str(), msg.body());
                if member != "Done" && member != "Failed" {
                    continue;
                }
                let Ok((rid, text)) = body.deserialize::<(String, String)>() else {
                    continue;
                };
                if rid != request_id {
                    continue;
                }
                return outcome(member, text);
            }
            Diagnosis::Unavailable
        };
        tokio::time::timeout(timeout, wait).await.unwrap_or(Diagnosis::TimedOut)
    }

    async fn install_wine(&self) -> InstallOutcome {
        let Some(a) = self.assistant().await else {
            return InstallOutcome::Unavailable;
        };
        let inv = install_wine_invocation();
        let asked = Instant::now();
        let token = match a.request_confirmation("install_wine", &inv).await {
            Ok(t) => t,
            Err(zbus::Error::MethodError(..)) | Err(zbus::Error::FDO(_)) => {
                return InstallOutcome::Unavailable;
            }
            Err(e) => return InstallOutcome::Failed(e.to_string()),
        };
        if token.is_empty() {
            return empty_token_outcome(asked.elapsed());
        }
        match a.execute_tool(&inv, &token).await {
            Ok(json) => match serde_json::from_str::<ActionResult>(&json) {
                Ok(r) if r.ok => InstallOutcome::Installed(r.message),
                Ok(r) => InstallOutcome::Failed(r.message),
                Err(e) => InstallOutcome::Failed(format!("réponse illisible : {e}")),
            },
            Err(e) => InstallOutcome::Failed(e.to_string()),
        }
    }
}

/// Signal final (`Done` ou `Failed`) en issue de diagnostic.
pub fn outcome(member: &str, text: String) -> Diagnosis {
    if member == "Done" { Diagnosis::Done(text) } else { Diagnosis::Failed(text) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_signals_map_to_outcomes() {
        assert_eq!(outcome("Done", "ok".into()), Diagnosis::Done("ok".into()));
        assert_eq!(outcome("Failed", "non".into()), Diagnosis::Failed("non".into()));
    }

    #[test]
    fn empty_token_is_refusal_unless_late() {
        assert_eq!(empty_token_outcome(Duration::from_secs(3)), InstallOutcome::Refused);
        assert_eq!(empty_token_outcome(Duration::from_secs(300)), InstallOutcome::TimedOut);
        assert_eq!(empty_token_outcome(CONFIRMATION_TIMEOUT_HINT), InstallOutcome::TimedOut);
    }

    #[test]
    fn install_invocation_matches_catalog() {
        let inv = install_wine_invocation();
        let v: serde_json::Value = serde_json::from_str(&inv).unwrap();
        assert_eq!(v, serde_json::json!({"broker": {"action": "wine_install"}}));
        // Même invocation que celle produite par le catalogue d'outils.
        let parsed = osmose_proto::tools::parse_tool_call("install_wine", &serde_json::json!({})).unwrap();
        assert_eq!(serde_json::to_string(&parsed).unwrap(), inv);
        assert!(parsed.needs_confirmation());
    }
}
