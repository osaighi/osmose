//! `osmose-winrun` : lanceur d'applications Windows d'Osmose.
//!
//! - `osmose-winrun run <chemin> [args…]` : lance un programme Windows dans son propre
//!   préfixe Wine (`paths::wine_prefixes_dir()/<app_id>`, `WINEARCH=win64`), avec la recette
//!   mémorisée de l'application ; la sortie d'erreur est journalisée
//!   (`paths::wine_logs_dir()/<app_id>.log`, rotation à 2 Mo). En cas d'échec, une
//!   notification est affichée et un diagnostic IA est demandé à `osmosed`.
//! - `osmose-winrun fix <app_id> <fix_json>` : applique un correctif de la liste fermée
//!   (`osmose_proto::wine::WineFix`) puis l'ajoute à la recette.
//! - `osmose-winrun list [--json]` : applications connues.
//! - Mode binfmt_misc : `osmose-winrun <fichier MZ> [args…]`.
//!
//! Chaque processus Wine (programme, correctifs, création de préfixe) s'exécute dans un bac à
//! sable bubblewrap ([`sandbox`]) ; les nouvelles applications partagent un modèle de préfixe
//! en lecture seule, avec une couche d'écriture propre (overlayfs, [`prefix`]).
//!
//! Aucun shell n'est jamais utilisé : chaque commande est un programme absolu avec des
//! arguments séparés.

pub mod app;
pub mod appid;
pub mod binfmt;
pub mod crash;
pub mod desktop;
pub mod diag;
pub mod fsutil;
pub mod log;
pub mod pe;
pub mod prefix;
pub mod recipe;
pub mod sandbox;
pub mod wine;
