//! Arguments de la ligne de commande (aide et erreurs en français).

use std::ffi::OsString;
use std::path::PathBuf;

use clap::error::{ContextKind, ErrorKind};
use clap::{ArgAction, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use osmose_proto::assistant::ProviderKind;

const TEMPLATE: &str = "{about-with-newline}\nUtilisation : {usage}\n\n{all-args}{after-help}";

const PROVIDERS_HELP: &str =
    "chatgpt, claude (abonnement Pro/Max), claude-console, openai (clé API), anthropic (clé API)";

/// Outil en ligne de commande d'Osmose.
#[derive(Debug, Parser)]
#[command(
    name = "osm",
    version,
    about = "Osmose en ligne de commande : compte IA, assistant, applications, accès distant et diagnostic.",
    disable_help_flag = true,
    disable_version_flag = true,
    disable_help_subcommand = true,
    arg_required_else_help = true
)]
pub struct Cli {
    #[arg(short = 'h', long = "help", action = ArgAction::Help, global = true, help = "Afficher l'aide")]
    help: Option<bool>,
    #[arg(short = 'V', long = "version", action = ArgAction::Version, help = "Afficher la version")]
    version: Option<bool>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand, PartialEq)]
pub enum Command {
    /// Afficher l'état du compte IA
    Status,
    /// Lier un compte IA (chatgpt, claude, claude-console, openai, anthropic)
    Login {
        #[arg(value_name = "FOURNISSEUR", value_parser = parse_provider, help = PROVIDERS_HELP)]
        provider: ProviderKind,
        /// Importer des identifiants ChatGPT exportés d'une autre machine (fichier JSON)
        #[arg(long = "import", value_name = "FICHIER")]
        import: Option<PathBuf>,
    },
    /// Délier un compte IA (par défaut : le compte actif)
    Logout {
        #[arg(value_name = "FOURNISSEUR", value_parser = parse_provider, help = PROVIDERS_HELP)]
        provider: Option<ProviderKind>,
    },
    /// Choisir le compte IA actif parmi les comptes liés
    Use {
        #[arg(value_name = "FOURNISSEUR", value_parser = parse_provider, help = PROVIDERS_HELP)]
        provider: ProviderKind,
    },
    /// Poser une question à l'assistant
    Ask {
        /// Question (entre guillemets ou en plusieurs mots)
        #[arg(value_name = "QUESTION", required = true, num_args = 1..)]
        question: Vec<String>,
        /// Conversation à poursuivre
        #[arg(short = 'c', long = "conversation", value_name = "ID", default_value = "cli", hide_default_value = true)]
        conversation: String,
        /// Commencer une nouvelle conversation (oublie l'historique)
        #[arg(short = 'n', long = "nouvelle")]
        new: bool,
    },
    /// Installer ou désinstaller des applications (paquets Debian)
    #[command(subcommand)]
    App(AppCommand),
    /// Compatibilité avec les applications Windows (Wine)
    #[command(subcommand)]
    Wine(WineCommand),
    /// Accès distant : appareils WireGuard et bureau à distance
    #[command(subcommand)]
    Remote(RemoteCommand),
    /// Diagnostiquer la machine (services, journal, connexions SSH refusées)
    Doctor,
    /// Programme officiel « claude » d'Anthropic (abonnement Claude)
    #[command(subcommand)]
    Claude(ClaudeCommand),
    /// Outil officiel « ant » d'Anthropic (compte Claude Console)
    #[command(name = "claude-console", subcommand)]
    ClaudeConsole(ConsoleCommand),
    /// Profil utilisateur (préférences mémorisées)
    #[command(subcommand)]
    Profile(ProfileCommand),
}

#[derive(Debug, Subcommand, PartialEq)]
pub enum AppCommand {
    /// Installer des paquets
    Install {
        #[arg(value_name = "PAQUET", required = true, num_args = 1..)]
        packages: Vec<String>,
    },
    /// Désinstaller des paquets
    Remove {
        #[arg(value_name = "PAQUET", required = true, num_args = 1..)]
        packages: Vec<String>,
    },
}

/// `osm wine …`. Le message d'osmose-winrun lancé hors session graphique (binfmt depuis SSH)
/// renvoie à « osm wine install » : garder ce nom (test `wine_install_matches_winrun_hint`).
#[derive(Debug, Subcommand, PartialEq)]
pub enum WineCommand {
    /// Installer Wine
    Install,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

#[derive(Debug, Subcommand, PartialEq)]
pub enum RemoteCommand {
    /// Autoriser un nouvel appareil (affiche son fichier de connexion et un QR code)
    AddDevice {
        /// Nom de l'appareil (minuscules, chiffres et tirets)
        #[arg(value_name = "NOM")]
        name: String,
        /// Enregistrer aussi le fichier de connexion (droits 0600)
        #[arg(short = 'o', long = "output", value_name = "FICHIER")]
        output: Option<PathBuf>,
    },
    /// Lister les appareils autorisés
    List,
    /// Révoquer un appareil
    Revoke {
        #[arg(value_name = "NOM")]
        name: String,
    },
    /// Limiter SSH au tunnel WireGuard (on) ou le rouvrir (off)
    Lockdown {
        /// on ou off
        #[arg(value_name = "ETAT", value_enum, hide_possible_values = true)]
        state: OnOff,
    },
}

#[derive(Debug, Subcommand, PartialEq)]
pub enum ClaudeCommand {
    /// Installer le programme officiel « claude » (script d'installation d'Anthropic, non modifié)
    Install,
}

#[derive(Debug, Subcommand, PartialEq)]
pub enum ConsoleCommand {
    /// Installer l'outil officiel « ant » (version publiée sur GitHub, somme SHA-256 vérifiée)
    Install {
        /// Version à installer (ex. 2.9.0) ; par défaut la dernière publiée
        #[arg(long = "release", value_name = "VERSION")]
        release: Option<String>,
    },
}

#[derive(Debug, Subcommand, PartialEq)]
pub enum ProfileCommand {
    /// Afficher le profil
    Show,
    /// Revenir au profil par défaut (l'accueil sera proposé de nouveau)
    Reset,
}

/// Nom d'un fournisseur sur la ligne de commande (alias courts acceptés).
pub fn parse_provider(s: &str) -> Result<ProviderKind, String> {
    let n = s.trim().to_ascii_lowercase().replace('-', "_");
    Ok(match n.as_str() {
        "chatgpt" => ProviderKind::Chatgpt,
        "claude" | "claude_subscription" | "claude_abonnement" => ProviderKind::ClaudeSubscription,
        "claude_console" | "console" | "ant" => ProviderKind::ClaudeConsole,
        "openai" | "openai_api_key" | "openai_key" => ProviderKind::OpenaiApiKey,
        "anthropic" | "anthropic_api_key" | "anthropic_key" => ProviderKind::AnthropicApiKey,
        _ => return Err(format!("fournisseur inconnu (choix : {PROVIDERS_HELP})")),
    })
}

/// Nom court à taper pour ce fournisseur (pour les conseils affichés).
pub fn short_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Chatgpt => "chatgpt",
        ProviderKind::ClaudeSubscription => "claude",
        ProviderKind::ClaudeConsole => "claude-console",
        ProviderKind::OpenaiApiKey => "openai",
        ProviderKind::AnthropicApiKey => "anthropic",
    }
}

fn localize(cmd: clap::Command) -> clap::Command {
    cmd.help_template(TEMPLATE)
        .subcommand_help_heading("Commandes")
        .subcommand_value_name("COMMANDE")
        .mut_subcommands(localize)
}

/// Définition complète (aide en français à tous les niveaux).
pub fn command() -> clap::Command {
    localize(Cli::command())
}

pub fn parse_from<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let matches = command().try_get_matches_from(args)?;
    Cli::from_arg_matches(&matches)
}

/// Message français pour une erreur d'analyse (hors aide et version).
pub fn french_error(e: &clap::Error) -> String {
    let ctx = |k: ContextKind| e.get(k).map(|v| v.to_string()).unwrap_or_default();
    let mut msg = match e.kind() {
        ErrorKind::InvalidSubcommand => format!("commande inconnue « {} »", ctx(ContextKind::InvalidSubcommand)),
        ErrorKind::UnknownArgument => format!("argument inattendu « {} »", ctx(ContextKind::InvalidArg)),
        ErrorKind::InvalidValue => {
            let valid = ctx(ContextKind::ValidValue);
            let mut m =
                format!("valeur « {} » invalide pour {}", ctx(ContextKind::InvalidValue), ctx(ContextKind::InvalidArg));
            if !valid.is_empty() {
                m.push_str(&format!(" (choix : {valid})"));
            }
            m
        }
        ErrorKind::ValueValidation => {
            let cause = std::error::Error::source(e).map(|s| s.to_string()).unwrap_or_default();
            format!(
                "valeur « {} » invalide pour {} : {cause}",
                ctx(ContextKind::InvalidValue),
                ctx(ContextKind::InvalidArg)
            )
        }
        ErrorKind::MissingRequiredArgument => {
            format!("argument obligatoire manquant : {}", ctx(ContextKind::InvalidArg))
        }
        ErrorKind::MissingSubcommand | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            "commande manquante".to_string()
        }
        ErrorKind::TooManyValues | ErrorKind::WrongNumberOfValues | ErrorKind::TooFewValues => {
            "nombre de valeurs incorrect".to_string()
        }
        ErrorKind::ArgumentConflict => "arguments incompatibles".to_string(),
        ErrorKind::InvalidUtf8 => "argument non UTF-8".to_string(),
        _ => "arguments invalides".to_string(),
    };
    let suggestion = [ContextKind::SuggestedSubcommand, ContextKind::SuggestedArg, ContextKind::SuggestedValue]
        .into_iter()
        .map(ctx)
        .find(|s| !s.is_empty());
    if let Some(s) = suggestion {
        msg.push_str(&format!(" ; vouliez-vous dire « {s} » ?"));
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, clap::Error> {
        parse_from(std::iter::once("osm").chain(args.iter().copied())).map(|c| c.command)
    }

    #[test]
    fn definition_is_consistent() {
        command().debug_assert();
    }

    #[test]
    fn parses_every_command() {
        assert_eq!(parse(&["status"]).unwrap(), Command::Status);
        assert_eq!(
            parse(&["login", "chatgpt"]).unwrap(),
            Command::Login { provider: ProviderKind::Chatgpt, import: None }
        );
        assert_eq!(
            parse(&["login", "chatgpt", "--import", "/tmp/c.json"]).unwrap(),
            Command::Login { provider: ProviderKind::Chatgpt, import: Some("/tmp/c.json".into()) }
        );
        assert_eq!(parse(&["logout"]).unwrap(), Command::Logout { provider: None });
        assert_eq!(
            parse(&["logout", "openai"]).unwrap(),
            Command::Logout { provider: Some(ProviderKind::OpenaiApiKey) }
        );
        assert_eq!(parse(&["use", "claude"]).unwrap(), Command::Use { provider: ProviderKind::ClaudeSubscription });
        assert_eq!(
            parse(&["ask", "Quelle", "est", "la", "mémoire ?"]).unwrap(),
            Command::Ask {
                question: vec!["Quelle".into(), "est".into(), "la".into(), "mémoire ?".into()],
                conversation: "cli".into(),
                new: false
            }
        );
        assert_eq!(
            parse(&["ask", "-n", "-c", "projet", "bonjour"]).unwrap(),
            Command::Ask { question: vec!["bonjour".into()], conversation: "projet".into(), new: true }
        );
        assert_eq!(
            parse(&["app", "install", "gimp", "inkscape"]).unwrap(),
            Command::App(AppCommand::Install { packages: vec!["gimp".into(), "inkscape".into()] })
        );
        assert_eq!(
            parse(&["app", "remove", "gimp"]).unwrap(),
            Command::App(AppCommand::Remove { packages: vec!["gimp".into()] })
        );
        assert_eq!(parse(&["wine", "install"]).unwrap(), Command::Wine(WineCommand::Install));
        assert_eq!(
            parse(&["remote", "add-device", "telephone", "--output", "t.conf"]).unwrap(),
            Command::Remote(RemoteCommand::AddDevice { name: "telephone".into(), output: Some("t.conf".into()) })
        );
        assert_eq!(parse(&["remote", "list"]).unwrap(), Command::Remote(RemoteCommand::List));
        assert_eq!(
            parse(&["remote", "revoke", "pc"]).unwrap(),
            Command::Remote(RemoteCommand::Revoke { name: "pc".into() })
        );
        assert_eq!(
            parse(&["remote", "lockdown", "on"]).unwrap(),
            Command::Remote(RemoteCommand::Lockdown { state: OnOff::On })
        );
        assert_eq!(
            parse(&["remote", "lockdown", "off"]).unwrap(),
            Command::Remote(RemoteCommand::Lockdown { state: OnOff::Off })
        );
        assert_eq!(parse(&["doctor"]).unwrap(), Command::Doctor);
        assert_eq!(parse(&["claude", "install"]).unwrap(), Command::Claude(ClaudeCommand::Install));
        assert_eq!(
            parse(&["claude-console", "install"]).unwrap(),
            Command::ClaudeConsole(ConsoleCommand::Install { release: None })
        );
        assert_eq!(
            parse(&["claude-console", "install", "--release", "2.9.0"]).unwrap(),
            Command::ClaudeConsole(ConsoleCommand::Install { release: Some("2.9.0".into()) })
        );
        assert_eq!(parse(&["profile", "show"]).unwrap(), Command::Profile(ProfileCommand::Show));
        assert_eq!(parse(&["profile", "reset"]).unwrap(), Command::Profile(ProfileCommand::Reset));
    }

    #[test]
    fn provider_aliases() {
        for (s, k) in [
            ("chatgpt", ProviderKind::Chatgpt),
            ("ChatGPT", ProviderKind::Chatgpt),
            ("claude", ProviderKind::ClaudeSubscription),
            ("claude_subscription", ProviderKind::ClaudeSubscription),
            ("claude-console", ProviderKind::ClaudeConsole),
            ("console", ProviderKind::ClaudeConsole),
            ("ant", ProviderKind::ClaudeConsole),
            ("openai", ProviderKind::OpenaiApiKey),
            ("openai-api-key", ProviderKind::OpenaiApiKey),
            ("anthropic", ProviderKind::AnthropicApiKey),
            ("anthropic_api_key", ProviderKind::AnthropicApiKey),
        ] {
            assert_eq!(parse_provider(s), Ok(k), "{s}");
        }
        for k in ProviderKind::ALL {
            assert_eq!(parse_provider(short_name(k)), Ok(k));
            assert_eq!(parse_provider(k.as_str()), Ok(k));
        }
        assert!(parse_provider("gemini").is_err());
    }

    #[test]
    fn errors_are_french() {
        let e = parse(&["login", "gemini"]).unwrap_err();
        let m = french_error(&e);
        assert!(m.contains("« gemini »") && m.contains("fournisseur inconnu"), "{m}");

        let e = parse(&["statut"]).unwrap_err();
        let m = french_error(&e);
        assert!(m.starts_with("commande inconnue « statut »"), "{m}");
        assert!(m.contains("vouliez-vous dire « status »"), "{m}");

        let e = parse(&["remote", "lockdown", "peut-être"]).unwrap_err();
        assert!(french_error(&e).contains("choix : on, off"), "{}", french_error(&e));

        let e = parse(&["app", "install"]).unwrap_err();
        assert!(french_error(&e).starts_with("argument obligatoire manquant"));

        let e = parse(&["status", "--verbeux"]).unwrap_err();
        assert!(french_error(&e).starts_with("argument inattendu « --verbeux »"));
    }

    #[test]
    fn api_keys_are_never_accepted_as_arguments() {
        // Une clé ne passe jamais par argv : `login` n'a pas d'argument pour elle.
        assert!(parse(&["login", "openai", "sk-secret"]).is_err());
        assert!(parse(&["login", "openai", "--key", "sk-secret"]).is_err());
    }

    #[test]
    fn help_is_french_everywhere() {
        let mut root = command();
        let help = root.render_help().to_string();
        assert!(help.contains("Utilisation : osm"), "{help}");
        assert!(help.contains("Commandes"), "{help}");
        assert!(help.contains("Afficher l'aide"));
        assert!(help.contains("Afficher la version"));
        assert!(!help.contains("Usage:") && !help.contains("Print help") && !help.contains("Commands:"), "{help}");
        for path in [&["remote", "add-device"][..], &["login"][..], &["ask"][..], &["claude-console", "install"][..]] {
            let mut cmd = command();
            cmd.build();
            let mut sub = &mut cmd;
            for p in path {
                sub = sub.find_subcommand_mut(p).unwrap();
            }
            let h = sub.render_help().to_string();
            assert!(h.contains("Utilisation : "), "{path:?}: {h}");
            assert!(h.contains("Afficher l'aide"), "{path:?}: {h}");
            assert!(!h.contains("Print help") && !h.contains("[default"), "{path:?}: {h}");
        }
        let e = parse(&["--help"]).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::DisplayHelp);
        let e = parse(&["remote", "-h"]).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::DisplayHelp);
        assert!(e.to_string().contains("Utilisation : osm remote"), "{e}");
        let e = parse(&["remote", "add-device", "--help"]).unwrap_err();
        let h = e.to_string();
        assert!(h.contains("Utilisation : osm remote add-device [OPTIONS] <NOM>"), "{h}");
        assert!(h.contains("Afficher l'aide") && !h.contains("Print help"), "{h}");
        let e = parse(&["--version"]).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::DisplayVersion);
    }

    #[test]
    fn wine_install_matches_winrun_hint() {
        // Texte exact d'osmose-winrun (crates/osmose-winrun/src/app.rs, Wine absent et aucune
        // session graphique pour confirmer) : « Installez-le avec « osm wine install » ».
        let hint = "osm wine install";
        let words: Vec<&str> = hint.split(' ').skip(1).collect();
        assert_eq!(parse(&words).unwrap(), Command::Wine(WineCommand::Install));
        let help = parse(&["wine", "--help"]).unwrap_err().to_string();
        assert!(help.contains("Utilisation : osm wine"), "{help}");
        assert!(help.contains("install") && help.contains("Installer Wine"), "{help}");
    }
}
