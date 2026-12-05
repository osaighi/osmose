//! `osmosed` : agent IA de session d'Osmose (D-Bus `org.osmose.Assistant1`, bus de session).
//!
//! - [`core`] : fournisseurs, conversations, confirmations, jetons, exécution des outils ;
//! - [`dbus`] : serveur D-Bus (signatures identiques à `osmose_proto::dbus::AssistantProxy`) ;
//! - [`local`] : outils exécutés dans la session (`system_info`, applications, Wine…) ;
//! - [`prompt`] : instructions système (anglais, stables d'une requête à l'autre).
//!
//! La sortie du modèle n'est jamais exécutée comme une commande : chaque appel d'outil est
//! typé et validé (`parse_tool_call`), confirmé par l'utilisateur s'il modifie le système,
//! puis exécuté (broker système ou action locale sans shell). Les données `user_only` ne
//! partent que vers l'utilisateur (signal `user_only`).

pub mod broker;
pub mod config;
pub mod confirm;
pub mod core;
pub mod dbus;
pub mod events;
pub mod history;
pub mod invocation;
pub mod local;
pub mod prompt;
pub mod providers;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod testutil;
