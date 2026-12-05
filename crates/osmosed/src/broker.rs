//! Client du broker système (`org.osmose.Broker1`, bus système).

use async_trait::async_trait;
use osmose_proto::broker::{ActionResult, BrokerAction};
use osmose_proto::dbus::BrokerProxy;
use tokio::sync::Mutex;

#[async_trait]
pub trait BrokerClient: Send + Sync {
    /// `Execute(action_json)` → JSON d'`ActionResult`, ou message d'erreur de transport.
    async fn execute(&self, action_json: &str) -> Result<String, String>;
}

/// Connexion paresseuse au bus système (rétablie après une erreur de transport).
#[derive(Default)]
pub struct SystemBroker {
    conn: Mutex<Option<zbus::Connection>>,
}

impl SystemBroker {
    async fn connection(&self) -> zbus::Result<zbus::Connection> {
        let mut g = self.conn.lock().await;
        if let Some(c) = g.as_ref() {
            return Ok(c.clone());
        }
        let c = zbus::connection::Builder::system().build().await?;
        *g = Some(c.clone());
        Ok(c)
    }
}

#[async_trait]
impl BrokerClient for SystemBroker {
    async fn execute(&self, action_json: &str) -> Result<String, String> {
        let conn = self.connection().await.map_err(|e| e.to_string())?;
        let proxy = BrokerProxy::builder(&conn)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|e| e.to_string())?;
        match proxy.execute(action_json).await {
            Ok(s) => Ok(s),
            Err(e) => {
                if !matches!(e, zbus::Error::MethodError(..)) {
                    *self.conn.lock().await = None;
                }
                Err(e.to_string())
            }
        }
    }
}

/// Exécute une action du broker ; toute erreur devient un `ActionResult` en échec.
pub async fn execute(client: &dyn BrokerClient, action: &BrokerAction) -> ActionResult {
    if matches!(action, BrokerAction::WineFixApply { .. }) {
        return ActionResult::err("Action non disponible par le service système.");
    }
    if let Err(e) = action.validate() {
        return ActionResult::err(e.0);
    }
    let json = match serde_json::to_string(action) {
        Ok(j) => j,
        Err(e) => return ActionResult::err(format!("Action non sérialisable : {e}")),
    };
    match client.execute(&json).await {
        Ok(s) => serde_json::from_str::<ActionResult>(&s)
            .unwrap_or_else(|_| ActionResult::err("Réponse illisible du service système d'Osmose.")),
        Err(e) => ActionResult::err(format!("Le service système d'Osmose (osmose-broker) est injoignable : {e}")),
    }
}
