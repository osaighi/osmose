//! Côté D-Bus : service `org.osmose.Shell1`, appels et signaux de `org.osmose.Assistant1`.
//!
//! Tourne dans un fil dédié (runtime tokio mono-fil). Les résultats sont transmis à
//! l'interface par [`crate::ui::post`] (exécuté dans la boucle d'événements Slint).

use std::time::Duration;

use futures::StreamExt;
use osmose_proto::assistant::{LinkStatus, LoginChallenge, ProviderKind, ToolProposal};
use osmose_proto::dbus::{AssistantProxy, SHELL_BUS_NAME, SHELL_PATH, ShellProxy};
use osmose_proto::profile::Profile;
use tokio::sync::mpsc::UnboundedReceiver;
use zbus::Connection;

use crate::model::{AgentEvent, Conv, Hub};
use crate::ui::{Msg, post};

/// Délai maximal d'un appel (la connexion à un compte peut prendre du temps).
pub const METHOD_TIMEOUT: Duration = Duration::from_secs(120);
/// Délai pour joindre une instance existante (`--toggle`, `--gate`).
pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(5);
/// Taille maximale du titre et du corps d'une notification reçue.
pub const MAX_NOTIFY_TITLE: usize = 120;
pub const MAX_NOTIFY_BODY: usize = 2000;
/// Délai avant de considérer l'agent comme arrêté (redémarrage rapide toléré).
const AGENT_RESTART_GRACE: Duration = Duration::from_secs(3);

/// Commande envoyée par l'interface.
pub enum Cmd {
    /// Relit le statut de liaison et le profil.
    Refresh,
    Ask {
        conv: Conv,
        prompt: String,
    },
    Confirm {
        conv: Option<Conv>,
        request_id: String,
        proposal_id: String,
        approved: bool,
    },
    Cancel {
        request_id: String,
    },
    Reset {
        conv: Conv,
    },
    /// `seq` : numéro de la tentative de connexion (`Gate::choose`), rendu avec la réponse.
    StartLogin {
        provider: ProviderKind,
        seq: u64,
    },
    /// URL de retour collée ou clé API (jamais journalisée).
    CompleteLogin {
        provider: ProviderKind,
        secret: String,
        seq: u64,
    },
    FinishOnboarding,
}

/// Texte d'une notification reçue par D-Bus : sans caractères de contrôle, borné.
pub fn clean_text(s: &str, max: usize) -> String {
    let mut out: String = s.chars().map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out.trim().to_string()
}

/// Service `org.osmose.Shell1` (instance unique).
pub struct ShellService;

#[zbus::interface(name = "org.osmose.Shell1")]
impl ShellService {
    async fn toggle_assistant(&self) {
        post(Msg::ToggleAssistant);
    }

    async fn show_gate(&self) {
        post(Msg::ShowGate);
    }

    async fn notify(&self, title: &str, body: &str) -> zbus::fdo::Result<()> {
        let title = clean_text(title, MAX_NOTIFY_TITLE);
        let body = clean_text(body, MAX_NOTIFY_BODY);
        if title.is_empty() && body.is_empty() {
            return Err(zbus::fdo::Error::InvalidArgs("notification vide".into()));
        }
        post(Msg::Notify { title, body });
        Ok(())
    }
}

/// Connexion au bus de session (une seule par processus).
pub async fn connect() -> zbus::Result<Connection> {
    zbus::connection::Builder::session().method_timeout(METHOD_TIMEOUT).build().await
}

/// Drapeaux de prise du nom : ni remplacement d'une instance existante, ni file d'attente.
/// (Les drapeaux par défaut de zbus autorisent le remplacement : une seconde instance
/// prendrait le nom à la première.)
pub fn name_flags() -> zbus::fdo::RequestNameFlags {
    zbus::fdo::RequestNameFlags::DO_NOT_QUEUE
}

/// Publie le service et prend le nom `org.osmose.Shell1`. `Ok(false)` : une autre instance l'a.
pub async fn claim(conn: &Connection) -> zbus::Result<bool> {
    conn.object_server().at(SHELL_PATH, ShellService).await?;
    match conn.request_name_with_flags(SHELL_BUS_NAME, name_flags()).await {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner | zbus::fdo::RequestNameReply::AlreadyOwner) => Ok(true),
        Ok(_) | Err(zbus::Error::NameTaken) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Action demandée à une instance existante.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remote {
    Toggle,
    Gate,
}

/// Transmet `action` à l'instance en cours. `Ok(false)` si aucune instance ne tourne.
pub async fn forward(conn: &Connection, action: Remote) -> zbus::Result<bool> {
    let call = async {
        let dbus = zbus::fdo::DBusProxy::new(conn).await?;
        let name = zbus::names::BusName::try_from(SHELL_BUS_NAME)?;
        if !dbus.name_has_owner(name).await? {
            return Ok(false);
        }
        let shell = ShellProxy::new(conn).await?;
        match action {
            Remote::Toggle => shell.toggle_assistant().await?,
            Remote::Gate => shell.show_gate().await?,
        }
        Ok(true)
    };
    match tokio::time::timeout(CLIENT_TIMEOUT, call).await {
        Ok(r) => r,
        Err(_) => Err(zbus::Error::Failure("l'instance en cours ne répond pas".into())),
    }
}

/// Message français pour une erreur d'appel à l'agent.
pub fn agent_error_fr(e: &zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, detail, _) => {
            let n = name.as_str();
            if n.ends_with("ServiceUnknown") || n.ends_with("NameHasNoOwner") {
                "L'agent Osmose ne répond pas (service arrêté). Réessayez dans un instant.".into()
            } else if n.ends_with("NoReply") || n.ends_with("Timeout") {
                "L'agent Osmose n'a pas répondu à temps.".into()
            } else {
                match detail.as_deref() {
                    Some(d) if !d.is_empty() => clean_text(d, 500),
                    _ => "L'agent Osmose a refusé la demande.".into(),
                }
            }
        }
        zbus::Error::FDO(fdo) => match fdo.as_ref() {
            zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_) => {
                "L'agent Osmose ne répond pas (service arrêté). Réessayez dans un instant.".into()
            }
            zbus::fdo::Error::NoReply(_) | zbus::fdo::Error::Timeout(_) => {
                "L'agent Osmose n'a pas répondu à temps.".into()
            }
            other => clean_text(&other.to_string(), 500),
        },
        zbus::Error::InputOutput(_) => "Bus de session indisponible.".into(),
        _ => "Erreur de communication avec l'agent Osmose.".into(),
    }
}

/// Transforme un signal de l'agent en événement.
pub fn parse_signal(member: &str, body: &zbus::message::Body) -> Option<AgentEvent> {
    if member == "LinkChanged" {
        let (json,): (String,) = body.deserialize().ok()?;
        return serde_json::from_str::<LinkStatus>(&json).ok().map(AgentEvent::Link);
    }
    let (request_id, text): (String, String) = body.deserialize().ok()?;
    Some(match member {
        "Delta" => AgentEvent::Delta { request_id, text },
        "ToolActivity" => AgentEvent::Activity { request_id, summary: text },
        "ToolProposal" => {
            let p: ToolProposal = serde_json::from_str(&text).ok()?;
            if p.request_id != request_id {
                return None;
            }
            AgentEvent::Proposal(p)
        }
        "UserOnly" => AgentEvent::UserOnly { request_id, payload_json: text },
        "Done" => AgentEvent::Done { request_id, final_text: text },
        "Failed" => AgentEvent::Failed { request_id, message: text },
        _ => return None,
    })
}

async fn refresh(agent: &AssistantProxy<'static>) {
    let link = match agent.link_status().await {
        Ok(j) => j,
        Err(e) => {
            post(Msg::Unreachable(agent_error_fr(&e)));
            return;
        }
    };
    match serde_json::from_str::<LinkStatus>(&link) {
        Ok(l) => post(Msg::Agent(AgentEvent::Link(l))),
        Err(_) => post(Msg::Unreachable("Réponse inattendue de l'agent Osmose.".into())),
    }
    match agent.get_profile().await.map(|j| serde_json::from_str::<Profile>(&j)) {
        Ok(Ok(p)) => post(Msg::Profile(p)),
        Ok(Err(_)) => post(Msg::Unreachable("Profil illisible.".into())),
        Err(e) => post(Msg::Unreachable(agent_error_fr(&e))),
    }
}

async fn handle(agent: AssistantProxy<'static>, cmd: Cmd) {
    match cmd {
        Cmd::Refresh => refresh(&agent).await,
        Cmd::Ask { conv, prompt } => match agent.ask(Hub::conversation_id(conv), &prompt, "shell").await {
            Ok(request_id) => post(Msg::AskStarted { conv, request_id }),
            Err(e) => post(Msg::AskFailed { conv, msg: agent_error_fr(&e) }),
        },
        Cmd::Confirm { conv, request_id, proposal_id, approved } => {
            if let Err(e) = agent.confirm(&request_id, &proposal_id, approved).await {
                post(Msg::ConfirmFailed { conv, proposal_id, msg: agent_error_fr(&e) });
            }
        }
        Cmd::Cancel { request_id } => {
            let _ = agent.cancel(&request_id).await;
        }
        Cmd::Reset { conv } => {
            let _ = agent.reset_conversation(Hub::conversation_id(conv)).await;
        }
        Cmd::StartLogin { provider, seq } => match agent.start_login(provider.as_str()).await {
            Ok(j) => match serde_json::from_str::<LoginChallenge>(&j) {
                Ok(challenge) => post(Msg::Challenge { seq, challenge }),
                Err(_) => post(Msg::LoginError(Some(seq), "Réponse de connexion illisible.".into())),
            },
            Err(e) => post(Msg::LoginError(Some(seq), agent_error_fr(&e))),
        },
        Cmd::CompleteLogin { provider, secret, seq } => {
            let r = agent.complete_login(provider.as_str(), &secret).await;
            drop(secret);
            match r {
                Ok(j) => match serde_json::from_str::<LinkStatus>(&j) {
                    Ok(l) if l.linked => post(Msg::Agent(AgentEvent::Link(l))),
                    Ok(l) => post(Msg::LoginError(
                        Some(seq),
                        l.detail.unwrap_or_else(|| "La connexion n'a pas abouti. Réessayez.".into()),
                    )),
                    Err(_) => post(Msg::LoginError(Some(seq), "Réponse de connexion illisible.".into())),
                },
                Err(e) => post(Msg::LoginError(Some(seq), agent_error_fr(&e))),
            }
        }
        Cmd::FinishOnboarding => {
            let r = async {
                let mut p: Profile = serde_json::from_str(&agent.get_profile().await?)
                    .map_err(|_| zbus::Error::Failure("profil illisible".into()))?;
                p.onboarded = true;
                let json = serde_json::to_string(&p).map_err(|_| zbus::Error::Failure("profil".into()))?;
                agent.set_profile(&json).await?;
                Ok::<Profile, zbus::Error>(p)
            }
            .await;
            match r {
                Ok(p) => post(Msg::Onboarded(p)),
                Err(e) => {
                    post(Msg::LoginError(None, format!("Impossible d'enregistrer le profil : {}", agent_error_fr(&e))))
                }
            }
        }
    }
}

/// Boucle principale du fil D-Bus.
pub async fn run(conn: Connection, mut rx: UnboundedReceiver<Cmd>) {
    let agent = match AssistantProxy::new(&conn).await {
        Ok(a) => a,
        Err(e) => {
            post(Msg::Unreachable(agent_error_fr(&e)));
            return;
        }
    };
    let mut signals = match agent.inner().receive_all_signals().await {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("osmose-shell : abonnement aux signaux impossible : {e}");
            None
        }
    };
    let mut owners = agent.inner().receive_owner_changed().await.ok();
    let mut lost_at: Option<tokio::time::Instant> = None;
    loop {
        let grace = async {
            match lost_at {
                Some(t) => tokio::time::sleep_until(t + AGENT_RESTART_GRACE).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            cmd = rx.recv() => match cmd {
                Some(cmd) => {
                    tokio::spawn(handle(agent.clone(), cmd));
                }
                None => break,
            },
            Some(msg) = async { match signals.as_mut() { Some(s) => s.next().await, None => std::future::pending().await } } => {
                let Some(member) = msg.header().member().map(|m| m.to_string()) else { continue };
                if let Some(ev) = parse_signal(&member, &msg.body()) {
                    post(Msg::Agent(ev));
                }
            }
            Some(owner) = async { match owners.as_mut() { Some(s) => s.next().await, None => std::future::pending().await } } => {
                match owner {
                    Some(_) => {
                        lost_at = None;
                        tokio::spawn(handle(agent.clone(), Cmd::Refresh));
                    }
                    None => {
                        post(Msg::AgentLost);
                        lost_at = Some(tokio::time::Instant::now());
                    }
                }
            }
            _ = grace => {
                lost_at = None;
                tokio::spawn(handle(agent.clone(), Cmd::Refresh));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_text_is_cleaned_and_bounded() {
        assert_eq!(clean_text("  Bonjour\u{1b}[31m  ", 50), "Bonjour [31m");
        assert_eq!(clean_text("a\nb", 50), "a\nb");
        let long = "é".repeat(MAX_NOTIFY_TITLE + 10);
        let t = clean_text(&long, MAX_NOTIFY_TITLE);
        assert_eq!(t.chars().count(), MAX_NOTIFY_TITLE + 1);
        assert!(t.ends_with('…'));
    }

    #[test]
    fn single_instance_never_replaces_or_queues() {
        let f = name_flags();
        assert!(f.contains(zbus::fdo::RequestNameFlags::DO_NOT_QUEUE));
        assert!(!f.contains(zbus::fdo::RequestNameFlags::REPLACE_EXISTING));
        assert!(!f.contains(zbus::fdo::RequestNameFlags::ALLOW_REPLACEMENT));
    }

    #[test]
    fn agent_errors_are_french() {
        let e = zbus::Error::FDO(Box::new(zbus::fdo::Error::ServiceUnknown("x".into())));
        assert!(agent_error_fr(&e).contains("ne répond pas"));
        let e = zbus::Error::FDO(Box::new(zbus::fdo::Error::AccessDenied("Refusé : auto-approbation".into())));
        assert!(agent_error_fr(&e).contains("auto-approbation"));
    }
}
