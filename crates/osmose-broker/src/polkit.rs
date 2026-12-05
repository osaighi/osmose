//! Autorisation polkit de l'appelant.
//!
//! `org.freedesktop.PolicyKit1.Authority.CheckAuthorization(
//!     IN (sa{sv}) subject, IN s action_id, IN a{ss} details, IN u flags, IN s cancellation_id,
//!     OUT (bba{ss}) result)`
//!
//! Le sujet est `("system-bus-name", {"name": <nom unique de l'émetteur>})` : polkit résout
//! lui-même le processus et l'utilisateur derrière ce nom (pas de course sur le PID).
//! Aucune interaction (`flags = 0`) : une demande d'authentification (`is_challenge`) vaut refus.

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zbus::{Connection, Variant};

/// Sujet polkit `(sa{sv})`.
#[derive(Debug, Serialize, zbus::Type)]
pub struct Subject<'a> {
    pub kind: &'a str,
    pub details: HashMap<&'a str, Variant<'a>>,
}

/// Résultat polkit `(bba{ss})`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, zbus::Type)]
pub struct AuthorizationResult {
    pub is_authorized: bool,
    pub is_challenge: bool,
    pub details: HashMap<String, String>,
}

#[zbus::proxy(
    interface = "org.freedesktop.PolicyKit1.Authority",
    default_service = "org.freedesktop.PolicyKit1",
    default_path = "/org/freedesktop/PolicyKit1/Authority"
)]
pub trait Authority {
    fn check_authorization(
        &self,
        subject: &Subject<'_>,
        action_id: &str,
        details: &HashMap<&str, &str>,
        flags: u32,
        cancellation_id: &str,
    ) -> zbus::Result<AuthorizationResult>;
}

/// Décision pour une action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Authorized,
    Denied,
    /// Polkit exigerait une authentification interactive : refusé (pas d'agent ici).
    Challenge,
}

/// Délai maximal d'une vérification polkit.
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);

/// Vérifie que `sender` (nom unique D-Bus) est autorisé pour `action_id`.
pub async fn check(conn: &Connection, sender: &str, action_id: &str) -> Result<Decision, String> {
    let fut = async {
        let proxy = AuthorityProxy::builder(conn).cache_properties(zbus::proxy::CacheProperties::No).build().await?;
        let mut details = HashMap::new();
        details.insert("name", Variant::from(sender));
        let subject = Subject { kind: "system-bus-name", details };
        proxy.check_authorization(&subject, action_id, &HashMap::new(), 0, "").await
    };
    match tokio::time::timeout(CHECK_TIMEOUT, fut).await {
        Err(_) => Err("délai dépassé".into()),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(r)) if r.is_authorized => Ok(Decision::Authorized),
        Ok(Ok(r)) if r.is_challenge => Ok(Decision::Challenge),
        Ok(Ok(_)) => Ok(Decision::Denied),
    }
}
