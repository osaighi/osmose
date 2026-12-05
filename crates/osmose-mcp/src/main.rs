//! osmose-mcp : serveur MCP d'Osmose sur stdio (lancé par Claude Code).
//!
//! stdout est réservé au protocole JSON-RPC ; les messages de diagnostic vont sur stderr.

use std::process::ExitCode;
use std::time::Duration;

use osmose_mcp::backend::{SessionAssistant, SystemBroker};
use osmose_mcp::server::OsmoseMcp;
use osmose_mcp::tty::DevTty;
use rmcp::ServiceExt;

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("osmose-mcp {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(4).build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("osmose-mcp : démarrage impossible : {e}");
            return ExitCode::FAILURE;
        }
    };
    let code = rt.block_on(async {
        let handler = OsmoseMcp::new(SessionAssistant::default(), SystemBroker::default(), DevTty::default());
        let running = match handler.serve(rmcp::transport::stdio_pipes()).await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("osmose-mcp : initialisation MCP échouée : {e}");
                return ExitCode::FAILURE;
            }
        };
        match running.waiting().await {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("osmose-mcp : arrêt anormal : {e}");
                ExitCode::FAILURE
            }
        }
    });
    // Un dialogue sur le terminal peut encore attendre une réponse : ne pas le laisser
    // retarder la sortie.
    rt.shutdown_timeout(Duration::from_millis(500));
    code
}
