//! `osmose-broker` : service D-Bus **système** (root) d'Osmose.
//!
//! Il implémente exactement `osmose_proto::dbus::BrokerProxy` (`org.osmose.Broker1`) :
//! chaque appel est désérialisé strictement (`BrokerAction`), revalidé, autorisé par polkit
//! (`CheckAuthorization`, sujet `system-bus-name` = émetteur du message), journalisé
//! (audit sur stderr → journald), puis exécuté **sans shell** par un [`runner::CommandRunner`]
//! (chemins absolus, environnement vidé, délais, une seule action modifiante à la fois).
//!
//! Il n'existe **aucun** mode qui contourne polkit : les tests remplacent seulement
//! l'exécuteur de commandes et les chemins/sondes ([`config::Config`]), et parlent
//! à un faux service polkit sur un bus D-Bus privé.

pub mod actions;
pub mod config;
pub mod download;
pub mod fsutil;
pub mod log;
pub mod polkit;
pub mod runner;
pub mod service;
pub mod timefmt;

#[cfg(test)]
pub(crate) mod testutil;

/// Version exposée par la propriété D-Bus `Version` : `"<version de la crate>/<version du contrat>"`.
pub fn version_string() -> String {
    format!("{}/{}", env!("CARGO_PKG_VERSION"), osmose_proto::CONTRACT_VERSION)
}
