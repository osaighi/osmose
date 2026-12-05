//! Accès aux services Osmose : `osmosed` (bus de session) et `osmose-broker` (bus système).
//!
//! Les traits permettent de tester la logique d'appel avec des faux ; les implémentations
//! réelles utilisent les proxys du contrat (`osmose_proto::dbus`).

use std::future::Future;
use std::time::Duration;

use osmose_proto::dbus::{AssistantProxy, BrokerProxy};
use tokio::sync::Mutex;
use zbus::Connection;

/// Erreur d'appel d'un service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    /// Service injoignable (bus absent, service non démarré ou non activable…) : la
    /// requête n'a pas été traitée.
    Unreachable(String),
    /// Requête peut-être reçue mais pas de réponse (délai dépassé, service arrêté en cours
    /// d'appel) : l'issue est inconnue, il ne faut surtout pas la rejouer ailleurs.
    Unknown(String),
    /// Le service a répondu par une erreur.
    Failed(String),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(m) | Self::Unknown(m) | Self::Failed(m) => f.write_str(m),
        }
    }
}

/// `org.osmose.Assistant1` (osmosed).
pub trait AssistantApi: Send + Sync + 'static {
    /// Jeton à usage unique, ou `""` si l'utilisateur refuse.
    fn request_confirmation(
        &self,
        tool: &str,
        invocation_json: &str,
    ) -> impl Future<Output = Result<String, BackendError>> + Send;
    /// JSON d'`ActionResult`.
    fn execute_tool(
        &self,
        invocation_json: &str,
        token: &str,
    ) -> impl Future<Output = Result<String, BackendError>> + Send;
}

/// `org.osmose.Broker1` (osmose-broker).
pub trait BrokerApi: Send + Sync + 'static {
    /// JSON d'`ActionResult`.
    fn execute(&self, action_json: &str) -> impl Future<Output = Result<String, BackendError>> + Send;
}

/// Noms d'erreurs D-Bus qui signifient « requête non remise » (rien n'a été exécuté).
fn unreachable_error_name(name: &str) -> bool {
    matches!(
        name,
        "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
            | "org.freedesktop.DBus.Error.NoServer"
            | "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownMethod"
    ) || name.starts_with("org.freedesktop.DBus.Error.Spawn")
}

/// Noms d'erreurs D-Bus qui signifient « requête remise, pas de réponse ».
fn unknown_outcome_error_name(name: &str) -> bool {
    matches!(
        name,
        "org.freedesktop.DBus.Error.NoReply"
            | "org.freedesktop.DBus.Error.Disconnected"
            | "org.freedesktop.DBus.Error.Timeout"
            | "org.freedesktop.DBus.Error.TimedOut"
    )
}

fn by_name(name: &str, text: String) -> BackendError {
    if unreachable_error_name(name) {
        BackendError::Unreachable(text)
    } else if unknown_outcome_error_name(name) {
        BackendError::Unknown(text)
    } else {
        BackendError::Failed(text)
    }
}

/// Classe une erreur zbus.
pub fn classify(e: zbus::Error) -> BackendError {
    match &e {
        zbus::Error::MethodError(name, msg, _) => {
            by_name(name.as_str(), msg.clone().unwrap_or_else(|| name.to_string()))
        }
        zbus::Error::FDO(fdo) => by_name(zbus::DBusError::name(fdo.as_ref()).as_str(), e.to_string()),
        // Échec d'établissement de la connexion : rien n'a été envoyé.
        zbus::Error::Address(_)
        | zbus::Error::Handshake(_)
        | zbus::Error::Connection(..)
        | zbus::Error::InterfaceNotFound => BackendError::Unreachable(e.to_string()),
        // Erreur d'E/S pendant l'appel (dont le délai `method_timeout`) : issue inconnue.
        zbus::Error::InputOutput(_) => BackendError::Unknown(e.to_string()),
        _ => BackendError::Failed(e.to_string()),
    }
}

/// Délai maximal d'un appel : la confirmation attend l'utilisateur (5 min côté osmosed) et
/// une installation de paquets peut durer longtemps (côté broker : `apt-get update` 15 min,
/// installation 60 min, reprise après `dpkg --configure -a` comprise).
const METHOD_TIMEOUT: Duration = Duration::from_secs(3 * 60 * 60);

/// Connexion paresseuse (rétablie au besoin) à un bus.
#[derive(Default)]
struct LazyBus {
    conn: Mutex<Option<Connection>>,
}

impl LazyBus {
    async fn get(&self, system: bool) -> Result<Connection, BackendError> {
        let mut guard = self.conn.lock().await;
        if let Some(c) = guard.as_ref() {
            return Ok(c.clone());
        }
        let builder = if system { zbus::connection::Builder::system() } else { zbus::connection::Builder::session() };
        let c = builder
            .method_timeout(METHOD_TIMEOUT)
            .build()
            .await
            .map_err(|e| BackendError::Unreachable(e.to_string()))?;
        *guard = Some(c.clone());
        Ok(c)
    }

    async fn reset(&self) {
        *self.conn.lock().await = None;
    }
}

/// osmosed sur le bus de session.
#[derive(Default)]
pub struct SessionAssistant {
    bus: LazyBus,
}

impl SessionAssistant {
    async fn proxy(&self) -> Result<AssistantProxy<'static>, BackendError> {
        let conn = self.bus.get(false).await?;
        AssistantProxy::builder(&conn)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(classify)
    }

    async fn after<T>(&self, r: Result<T, zbus::Error>) -> Result<T, BackendError> {
        match r {
            Ok(v) => Ok(v),
            Err(e) => {
                let e = classify(e);
                if !matches!(e, BackendError::Failed(_)) {
                    self.bus.reset().await;
                }
                Err(e)
            }
        }
    }
}

impl AssistantApi for SessionAssistant {
    async fn request_confirmation(&self, tool: &str, invocation_json: &str) -> Result<String, BackendError> {
        let p = self.proxy().await?;
        let r = p.request_confirmation(tool, invocation_json).await;
        self.after(r).await
    }

    async fn execute_tool(&self, invocation_json: &str, token: &str) -> Result<String, BackendError> {
        let p = self.proxy().await?;
        let r = p.execute_tool(invocation_json, token).await;
        self.after(r).await
    }
}

/// osmose-broker sur le bus système.
#[derive(Default)]
pub struct SystemBroker {
    bus: LazyBus,
}

impl BrokerApi for SystemBroker {
    async fn execute(&self, action_json: &str) -> Result<String, BackendError> {
        let conn = self.bus.get(true).await?;
        let p = BrokerProxy::builder(&conn)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(classify)?;
        match p.execute(action_json).await {
            Ok(s) => Ok(s),
            Err(e) => {
                let e = classify(e);
                if !matches!(e, BackendError::Failed(_)) {
                    self.bus.reset().await;
                }
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_classes() {
        let n = |name: &str| by_name(name, String::new());
        let unreachable = BackendError::Unreachable(String::new());
        let unknown = BackendError::Unknown(String::new());
        let failed = BackendError::Failed(String::new());
        assert_eq!(n("org.freedesktop.DBus.Error.ServiceUnknown"), unreachable);
        assert_eq!(n("org.freedesktop.DBus.Error.Spawn.ChildExited"), unreachable);
        assert_eq!(n("org.freedesktop.DBus.Error.NoReply"), unknown);
        assert_eq!(n("org.freedesktop.DBus.Error.Timeout"), unknown);
        assert_eq!(n("org.freedesktop.DBus.Error.AccessDenied"), failed);
        assert_eq!(n("org.osmose.Error.InvalidToken"), failed);
        let timeout = std::io::Error::new(std::io::ErrorKind::TimedOut, "délai");
        let io = zbus::Error::InputOutput(std::sync::Arc::new(timeout));
        assert!(matches!(classify(io), BackendError::Unknown(_)));
        let fdo = zbus::Error::FDO(Box::new(zbus::fdo::Error::NoReply("parti".into())));
        assert!(matches!(classify(fdo), BackendError::Unknown(_)));
        let fdo = zbus::Error::FDO(Box::new(zbus::fdo::Error::ServiceUnknown("absent".into())));
        assert!(matches!(classify(fdo), BackendError::Unreachable(_)));
        assert!(matches!(classify(zbus::Error::Failure("x".into())), BackendError::Failed(_)));
    }

    #[tokio::test]
    async fn missing_bus_is_unreachable() {
        // Adresse inexistante : la connexion échoue proprement.
        let r = zbus::connection::Builder::address("unix:path=/nonexistent/osmose-test-bus").build().await;
        let e = r.map(|_| ()).unwrap_err();
        assert!(matches!(classify(e), BackendError::Unreachable(_)));
    }
}
