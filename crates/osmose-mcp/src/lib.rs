//! osmose-mcp : serveur MCP (stdio) lancé par Claude Code.
//!
//! Expose le catalogue d'outils d'Osmose (`osmose_proto::tools`). Chaque appel est validé
//! strictement, confirmé par l'utilisateur via osmosed quand il modifie le système, puis
//! exécuté par osmosed. Le modèle ne reçoit jamais les données réservées à l'utilisateur.

pub mod backend;
pub mod engine;
pub mod server;
pub mod tty;
