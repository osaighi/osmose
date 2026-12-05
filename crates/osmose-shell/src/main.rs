//! `osmose-shell` : interface graphique de session d'Osmose.
//!
//! * `--daemon` : instance unique (`org.osmose.Shell1`), suit l'agent `org.osmose.Assistant1`,
//!   affiche la porte d'accès tant qu'aucun compte IA n'est relié ou que l'accueil n'est pas
//!   terminé, les dialogues de confirmation, les notifications et les données confidentielles.
//! * `--toggle` : affiche/masque l'assistant (Super+Espace) ; démarre l'instance si besoin.
//! * `--gate` : affiche la porte d'accès ; démarre l'instance si besoin.

slint::include_modules!();

mod backend;
mod model;
mod qr;
mod session;
mod ui;

use std::process::ExitCode;

use backend::{Cmd, Remote};

const USAGE: &str = "Utilisation : osmose-shell --daemon | --toggle | --gate

  --daemon   lance l'interface de session (instance unique)
  --toggle   affiche ou masque l'assistant (démarre l'interface si besoin)
  --gate     affiche la porte d'accès (compte IA, accueil)
  --help     affiche cette aide
  --version  affiche la version";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Daemon,
    Toggle,
    Gate,
}

fn parse_args(args: &[String]) -> Result<Mode, Option<&'static str>> {
    match args {
        [a] if a == "--daemon" => Ok(Mode::Daemon),
        [a] if a == "--toggle" => Ok(Mode::Toggle),
        [a] if a == "--gate" => Ok(Mode::Gate),
        [a] if a == "--help" || a == "-h" => Err(Some(USAGE)),
        [a] if a == "--version" || a == "-V" => Err(Some(concat!("osmose-shell ", env!("CARGO_PKG_VERSION")))),
        _ => Err(None),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match parse_args(&args) {
        Ok(m) => m,
        Err(Some(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(None) => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("osmose-shell : {e}");
            return ExitCode::FAILURE;
        }
    };
    let remote = match mode {
        Mode::Daemon => None,
        Mode::Toggle => Some(Remote::Toggle),
        Mode::Gate => Some(Remote::Gate),
    };
    let conn = match rt.block_on(backend::connect()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("osmose-shell : bus de session indisponible : {e}");
            return ExitCode::FAILURE;
        }
    };
    // Deux tentatives : une instance peut démarrer entre la vérification et la prise du nom.
    let mut owner = false;
    for _ in 0..2 {
        if let Some(action) = remote {
            match rt.block_on(backend::forward(&conn, action)) {
                Ok(true) => return ExitCode::SUCCESS,
                Ok(false) => {}
                Err(e) => {
                    eprintln!("osmose-shell : {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
        match rt.block_on(backend::claim(&conn)) {
            Ok(true) => {
                owner = true;
                break;
            }
            Ok(false) if remote.is_some() => continue,
            Ok(false) => {
                eprintln!("osmose-shell : l'interface est déjà lancée dans cette session.");
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("osmose-shell : bus de session indisponible : {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    if !owner {
        return ExitCode::FAILURE;
    }

    if let Err(e) = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(ui::window_attributes_hook)
        .select()
    {
        eprintln!("osmose-shell : affichage indisponible : {e}");
        return ExitCode::FAILURE;
    }
    let _ = slint::set_xdg_app_id("osmose-shell");

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Cmd>();
    ui::install(tx.clone());
    let spawned = std::thread::Builder::new().name("osmose-dbus".into()).spawn(move || {
        rt.block_on(backend::run(conn, rx));
    });
    if let Err(e) = spawned {
        eprintln!("osmose-shell : {e}");
        return ExitCode::FAILURE;
    }
    let _ = tx.send(Cmd::Refresh);
    match mode {
        Mode::Toggle => ui::post(ui::Msg::ToggleAssistant),
        Mode::Gate => ui::post(ui::Msg::ShowGate),
        Mode::Daemon => {}
    }
    match slint::run_event_loop_until_quit() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("osmose-shell : {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn arguments() {
        assert_eq!(parse_args(&a(&["--daemon"])), Ok(Mode::Daemon));
        assert_eq!(parse_args(&a(&["--toggle"])), Ok(Mode::Toggle));
        assert_eq!(parse_args(&a(&["--gate"])), Ok(Mode::Gate));
        assert!(matches!(parse_args(&a(&["--help"])), Err(Some(_))));
        assert_eq!(parse_args(&a(&[])), Err(None));
        assert_eq!(parse_args(&a(&["--daemon", "--gate"])), Err(None));
        assert_eq!(parse_args(&a(&["--toggle=1"])), Err(None));
    }
}
