//! `osm` : Osmose en ligne de commande.

mod assistant;
mod cli;
mod doctor;
mod install;
mod system;
mod term;

use std::io::Write;

use clap::error::ErrorKind;
use cli::{AppCommand, ClaudeCommand, Command, ConsoleCommand, OnOff, ProfileCommand, RemoteCommand, WineCommand};

/// Échec d'une commande.
#[derive(Debug)]
pub enum Fail {
    /// Message français affiché sur la sortie d'erreur (code 1).
    Msg(String),
    /// L'utilisateur a répondu non (code 1).
    Cancelled,
    /// Ctrl-C (code 130).
    Interrupted,
}

pub type Res<T = ()> = Result<T, Fail>;

async fn dispatch(command: Command) -> Res {
    match command {
        Command::Status => assistant::status().await,
        Command::Login { provider, import } => assistant::login(provider, import.as_deref()).await,
        Command::Logout { provider } => assistant::logout(provider).await,
        Command::Use { provider } => assistant::use_provider(provider).await,
        Command::Ask { question, conversation, new } => assistant::ask(&question, &conversation, new).await,
        Command::App(AppCommand::Install { packages }) => system::packages(true, packages).await,
        Command::App(AppCommand::Remove { packages }) => system::packages(false, packages).await,
        Command::Wine(WineCommand::Install) => system::wine_install().await,
        Command::Remote(RemoteCommand::AddDevice { name, output }) => system::remote_add_device(name, output).await,
        Command::Remote(RemoteCommand::List) => system::remote_list().await,
        Command::Remote(RemoteCommand::Revoke { name }) => system::remote_revoke(name).await,
        Command::Remote(RemoteCommand::Lockdown { state }) => system::remote_lockdown(state == OnOff::On).await,
        Command::Doctor => doctor::run().await,
        Command::Claude(ClaudeCommand::Install) => install::claude_install().await,
        Command::ClaudeConsole(ConsoleCommand::Install { release }) => install::ant_install(release).await,
        Command::Profile(ProfileCommand::Show) => assistant::profile_show().await,
        Command::Profile(ProfileCommand::Reset) => assistant::profile_reset().await,
    }
}

fn exit_code(r: Res) -> i32 {
    match r {
        Ok(()) => 0,
        Err(Fail::Msg(m)) => {
            eprintln!("osm : {m}");
            1
        }
        Err(Fail::Cancelled) => {
            eprintln!("Action annulée.");
            1
        }
        Err(Fail::Interrupted) => {
            eprintln!("Interrompu.");
            130
        }
    }
}

fn main() {
    let cli = match cli::parse_from(std::env::args_os()) {
        Ok(c) => c,
        Err(e) => {
            let code = match e.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    let _ = e.print();
                    0
                }
                ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                    let _ = e.print();
                    2
                }
                _ => {
                    let msg = cli::french_error(&e);
                    let end = if msg.ends_with(['?', '.']) { "" } else { "." };
                    eprintln!("osm : {msg}{end}\nAide : osm --help");
                    2
                }
            };
            std::process::exit(code);
        }
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("OSM_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .without_time()
        .with_target(false)
        .init();
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("osm : {e}");
            std::process::exit(1);
        }
    };
    let code = exit_code(rt.block_on(dispatch(cli.command)));
    let _ = std::io::stdout().flush();
    // Un fil de lecture du clavier peut rester bloqué : on n'attend pas sa fin.
    rt.shutdown_background();
    std::process::exit(code);
}
