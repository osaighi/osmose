//! Actions locales (exécutées dans la session de l'utilisateur, sans privilège).
//!
//! Aucun shell : `tokio::process::Command` avec des arguments séparés et des binaires
//! désignés par chemin absolu. Les programmes graphiques sont lancés dans leur propre unité
//! systemd utilisateur (`systemd-run --user`) pour quitter le cgroup d'osmosed.

pub mod apps;
pub mod cmd;
pub mod packages;
pub mod system_info;
pub mod wine;
