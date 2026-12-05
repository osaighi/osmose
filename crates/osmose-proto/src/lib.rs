//! Contrats partagés d'Osmose.
//!
//! Cette crate est la **source de vérité** des interfaces entre composants :
//! - [`paths`] : emplacements des fichiers (système et utilisateur) ;
//! - [`dbus`] : noms D-Bus et proxys `zbus` (le serveur de chaque interface doit
//!   respecter exactement ces signatures) ;
//! - [`broker`] : actions système typées et validées exécutées par `osmose-broker` ;
//! - [`tools`] : catalogue des outils exposés au modèle (osmosed et osmose-mcp) ;
//! - [`assistant`] : types échangés avec `osmosed` (statut de connexion, propositions…) ;
//! - [`profile`] : profil utilisateur persistant.
//!
//! Règle de sécurité transversale : la sortie d'un modèle n'est **jamais** exécutée comme
//! une commande shell. Elle est convertie en [`tools::ToolInvocation`] typée, validée, puis
//! (si elle modifie le système) confirmée par l'utilisateur avant exécution.

pub mod assistant;
pub mod broker;
pub mod dbus;
pub mod paths;
pub mod profile;
pub mod tools;
pub mod wine;

/// Nom d'affichage du produit. Pour renommer l'OS, changer cette constante,
/// `paths::PREFIX` et les noms D-Bus dans [`dbus`].
pub const PRODUCT_NAME: &str = "Osmose";

/// Nom transmis à OpenAI comme `agent_name_hint` (doit rester constant entre installations).
pub const AGENT_NAME_HINT: &str = "Osmose";

/// Version du contrat (incrémentée à chaque changement incompatible des interfaces).
pub const CONTRACT_VERSION: u32 = 1;
