//! Serveur D-Bus `org.osmose.Assistant1` (bus de session).
//!
//! Les signatures suivent exactement `osmose_proto::dbus::AssistantProxy`.

use std::sync::Arc;

use futures::StreamExt;
use osmose_proto::dbus::{ASSISTANT_BUS_NAME, ASSISTANT_PATH};
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, fdo, interface};

use crate::core::{ClientGone, Core, CoreError};
use crate::events::{Event, EventRx};

fn to_fdo(e: CoreError) -> fdo::Error {
    match e {
        CoreError::InvalidArgs(m) => fdo::Error::InvalidArgs(m),
        CoreError::Failed(m) => fdo::Error::Failed(m),
    }
}

fn json<T: serde::Serialize>(v: &T) -> fdo::Result<String> {
    serde_json::to_string(v).map_err(|e| fdo::Error::Failed(e.to_string()))
}

fn sender(hdr: &Header<'_>) -> Option<String> {
    hdr.sender().map(|s| s.to_string())
}

/// Futur résolu quand le client `name` (nom unique) quitte le bus. L'abonnement précède la
/// vérification de présence : un départ ne peut pas être manqué.
async fn client_gone(conn: &Connection, name: String) -> Option<ClientGone> {
    let dbus = fdo::DBusProxy::new(conn).await.ok()?;
    let mut changes = dbus.receive_name_owner_changed_with_args(&[(0, name.as_str())]).await.ok()?;
    let bus_name = zbus::names::BusName::try_from(name.as_str()).ok()?;
    let present = dbus.name_has_owner(bus_name).await.unwrap_or(true);
    Some(Box::pin(async move {
        if !present {
            return;
        }
        while let Some(signal) = changes.next().await {
            if signal.args().is_ok_and(|a| a.new_owner().is_none()) {
                return;
            }
        }
    }))
}

pub struct AssistantIface {
    core: Arc<Core>,
}

impl AssistantIface {
    pub fn new(core: Arc<Core>) -> Self {
        Self { core }
    }
}

#[interface(name = "org.osmose.Assistant1")]
impl AssistantIface {
    async fn link_status(&self) -> fdo::Result<String> {
        json(&self.core.link_status().await)
    }

    async fn start_login(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        provider: &str,
    ) -> fdo::Result<String> {
        let gone = match sender(&hdr) {
            Some(name) => client_gone(conn, name).await,
            None => None,
        };
        json(&self.core.start_login_for(provider, gone).await.map_err(to_fdo)?)
    }

    async fn complete_login(&self, provider: &str, callback_url_or_key: &str) -> fdo::Result<String> {
        json(&self.core.complete_login(provider, callback_url_or_key).await.map_err(to_fdo)?)
    }

    async fn logout(&self, provider: &str) -> fdo::Result<String> {
        json(&self.core.logout(provider).await.map_err(to_fdo)?)
    }

    async fn set_active_provider(&self, provider: &str) -> fdo::Result<String> {
        json(&self.core.set_active_provider(provider).await.map_err(to_fdo)?)
    }

    async fn ask(&self, conversation_id: &str, prompt: &str, client: &str) -> fdo::Result<String> {
        self.core.ask(conversation_id, prompt, client).map_err(to_fdo)
    }

    async fn confirm(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        request_id: &str,
        proposal_id: &str,
        approved: bool,
    ) -> fdo::Result<()> {
        self.core.confirm(request_id, proposal_id, approved, sender(&hdr).as_deref()).map_err(to_fdo)
    }

    async fn cancel(&self, request_id: &str) -> fdo::Result<()> {
        self.core.cancel(request_id);
        Ok(())
    }

    async fn reset_conversation(&self, conversation_id: &str) -> fdo::Result<()> {
        self.core.reset_conversation(conversation_id).map_err(to_fdo)
    }

    async fn request_confirmation(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        tool: &str,
        invocation_json: &str,
    ) -> fdo::Result<String> {
        self.core.request_confirmation(tool, invocation_json, sender(&hdr).as_deref()).await.map_err(to_fdo)
    }

    async fn execute_tool(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        invocation_json: &str,
        token: &str,
    ) -> fdo::Result<String> {
        self.core.execute_tool_from(invocation_json, token, sender(&hdr).as_deref()).await.map_err(to_fdo)
    }

    async fn get_profile(&self) -> fdo::Result<String> {
        self.core.get_profile().map_err(to_fdo)
    }

    async fn set_profile(&self, profile_json: &str) -> fdo::Result<()> {
        self.core.set_profile(profile_json).await.map_err(to_fdo)
    }

    #[zbus(signal)]
    async fn delta(emitter: &SignalEmitter<'_>, request_id: &str, text: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn tool_proposal(emitter: &SignalEmitter<'_>, request_id: &str, proposal_json: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn tool_activity(emitter: &SignalEmitter<'_>, request_id: &str, summary: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn user_only(emitter: &SignalEmitter<'_>, request_id: &str, payload_json: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn done(emitter: &SignalEmitter<'_>, request_id: &str, final_text: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn failed(emitter: &SignalEmitter<'_>, request_id: &str, message: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn link_changed(emitter: &SignalEmitter<'_>, status_json: &str) -> zbus::Result<()>;
}

async fn emit(e: &SignalEmitter<'_>, ev: Event) -> zbus::Result<()> {
    match ev {
        Event::Delta { request_id, text } => AssistantIface::delta(e, &request_id, &text).await,
        Event::ToolProposal { request_id, proposal_json } => {
            AssistantIface::tool_proposal(e, &request_id, &proposal_json).await
        }
        Event::ToolActivity { request_id, summary } => AssistantIface::tool_activity(e, &request_id, &summary).await,
        Event::UserOnly { request_id, payload_json } => AssistantIface::user_only(e, &request_id, &payload_json).await,
        Event::Done { request_id, final_text } => AssistantIface::done(e, &request_id, &final_text).await,
        Event::Failed { request_id, message } => AssistantIface::failed(e, &request_id, &message).await,
        Event::LinkChanged { status_json } => AssistantIface::link_changed(e, &status_json).await,
    }
}

/// Erreur de démarrage du service.
#[derive(Debug)]
pub enum ServeError {
    /// Le nom `org.osmose.Assistant1` appartient déjà à un autre processus.
    AlreadyRunning,
    Bus(zbus::Error),
}

impl std::fmt::Display for ServeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServeError::AlreadyRunning => write!(f, "{ASSISTANT_BUS_NAME} est déjà fourni par un autre processus"),
            ServeError::Bus(e) => write!(f, "D-Bus : {e}"),
        }
    }
}

impl std::error::Error for ServeError {}

impl From<zbus::Error> for ServeError {
    fn from(e: zbus::Error) -> Self {
        ServeError::Bus(e)
    }
}

/// Publie l'interface sur `conn`, démarre l'émission ordonnée des signaux puis réserve le
/// nom du service (instance unique : échec si le nom est déjà pris).
pub async fn serve(conn: &Connection, core: Arc<Core>, mut events: EventRx) -> Result<(), ServeError> {
    conn.object_server().at(ASSISTANT_PATH, AssistantIface::new(core)).await?;
    let emitter = SignalEmitter::new(conn, ASSISTANT_PATH)?.into_owned();
    tokio::spawn(async move {
        while let Some(ev) = events.recv().await {
            if let Err(e) = emit(&emitter, ev).await {
                tracing::debug!("signal non émis : {e}");
            }
        }
    });
    match conn.request_name_with_flags(ASSISTANT_BUS_NAME, RequestNameFlags::DO_NOT_QUEUE).await {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(()),
        Ok(_) | Err(zbus::Error::NameTaken) => Err(ServeError::AlreadyRunning),
        Err(e) => Err(e.into()),
    }
}
