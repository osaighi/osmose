//! `osmose-broker` : activé par D-Bus (`org.osmose.Broker1`, bus système), en root.
//! S'arrête seul après 5 minutes sans appel pour libérer la mémoire ; D-Bus le relancera
//! au prochain appel.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use osmose_broker::config::Config;
use osmose_broker::runner::SystemRunner;
use osmose_broker::service::{self, Broker};
use osmose_broker::{log_err, log_info, log_warn, version_string};
use osmose_proto::dbus::{BROKER_BUS_NAME, BROKER_PATH};
use tokio::signal::unix::{SignalKind, signal};

/// Arrêt après cette durée d'inactivité.
const IDLE_EXIT: Duration = Duration::from_secs(5 * 60);
const IDLE_CHECK: Duration = Duration::from_secs(15);

fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some_and(|a| a == "--version") {
        println!("osmose-broker {}", version_string());
        return ExitCode::SUCCESS;
    }
    if !nix::unistd::geteuid().is_root() {
        log_err!("osmose-broker doit être lancé en root (activation D-Bus du bus système).");
        return ExitCode::from(1);
    }
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o022));
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(4).build() {
        Ok(rt) => rt,
        Err(e) => {
            log_err!("démarrage impossible : {e}");
            return ExitCode::from(1);
        }
    };
    rt.block_on(run())
}

async fn run() -> ExitCode {
    let broker = Broker::new(Config::system(), Arc::new(SystemRunner));
    let activity = broker.activity();
    // Service publié d'abord, nom pris ensuite avec `DO_NOT_QUEUE` seul (voir
    // `service::name_flags`) : `Builder::name` demanderait aussi le remplacement.
    let conn = match zbus::connection::Builder::system().serve_at(BROKER_PATH, broker).build().await {
        Ok(c) => c,
        Err(e) => {
            log_err!("connexion au bus système impossible : {e}");
            return ExitCode::from(1);
        }
    };
    match service::claim_name(&conn).await {
        Ok(true) => {}
        Ok(false) => {
            // Une autre instance sert déjà les appels : on la laisse faire.
            log_warn!("{BROKER_BUS_NAME} est déjà détenu par une autre instance : arrêt.");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            log_err!("impossible de prendre le nom {BROKER_BUS_NAME} : {e}");
            return ExitCode::from(1);
        }
    }
    log_info!("osmose-broker {} prêt ({BROKER_BUS_NAME})", version_string());

    let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else {
        log_err!("gestion des signaux impossible");
        return ExitCode::from(1);
    };
    loop {
        tokio::select! {
            _ = term.recv() => { log_info!("arrêt demandé (SIGTERM)"); break; }
            _ = int.recv() => { log_info!("arrêt demandé (SIGINT)"); break; }
            _ = tokio::time::sleep(IDLE_CHECK) => {
                if activity.in_flight() == 0 && activity.idle_for() >= IDLE_EXIT {
                    log_info!("inactif depuis {} s : arrêt", IDLE_EXIT.as_secs());
                    break;
                }
            }
        }
    }
    // Plus de nouveaux appels : D-Bus réactivera un broker neuf si besoin. On termine
    // proprement les actions en cours (apt/dpkg ne doivent pas être interrompus).
    let _ = conn.release_name(BROKER_BUS_NAME).await;
    while activity.in_flight() > 0 {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    ExitCode::SUCCESS
}
