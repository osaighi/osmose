//! Agent de session d'Osmose (service utilisateur, D-Bus `org.osmose.Assistant1`).

use std::process::ExitCode;
use std::sync::Arc;

use osmosed::broker::SystemBroker;
use osmosed::config::Config;
use osmosed::core::Core;
use osmosed::dbus::{ServeError, serve};
use osmosed::events;
use osmosed::providers::default_factory;

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("OSMOSED_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    // journald horodate lui-même les lignes.
    tracing_subscriber::fmt().with_env_filter(filter).without_time().with_ansi(false).with_target(false).init();
}

async fn run() -> Result<(), ServeError> {
    let (tx, rx) = events::channel();
    let core = Core::new(Config::user_default(), tx, default_factory(), Arc::new(SystemBroker::default()));
    let conn = zbus::connection::Builder::session().build().await?;
    serve(&conn, core, rx).await?;
    tracing::info!("osmosed prêt");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| ServeError::Bus(zbus::Error::InputOutput(Arc::new(e))))?;
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    tracing::info!("arrêt d'osmosed");
    Ok(())
}

fn main() -> ExitCode {
    init_logging();
    // Un seul fil d'exécution : l'agent passe l'essentiel de son temps à attendre (mémoire minimale).
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("osmosed : environnement d'exécution indisponible : {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(ServeError::AlreadyRunning) => {
            eprintln!("osmosed : une autre instance est déjà active sur ce bus de session.");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("osmosed : {e}");
            ExitCode::FAILURE
        }
    }
}
