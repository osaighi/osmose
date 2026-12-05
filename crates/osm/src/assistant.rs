//! Client de l'agent de session `osmosed` (org.osmose.Assistant1) : compte IA, questions, profil.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use futures::StreamExt;
use osmose_proto::assistant::{AiSettings, LinkStatus, LoginChallenge, ProposalOrigin, ProviderKind, ToolProposal};
use osmose_proto::dbus::AssistantProxy;
use osmose_proto::profile::{Profile, SkillLevel, Theme, UsageKind};
use serde_json::Value;

use crate::cli::short_name;
use crate::term::{self, sanitize};
use crate::{Fail, Res};

/// Durée maximale d'attente d'une connexion par navigateur (comme `osmosed`).
const LOGIN_WAIT: Duration = Duration::from_secs(20 * 60);
/// Taille maximale d'un fichier d'identifiants importé.
const MAX_IMPORT: u64 = 64 * 1024;

/// Message français d'une erreur D-Bus (`service` nomme le service appelé).
pub fn dbus_message(e: &zbus::Error, service: &str) -> String {
    match e {
        zbus::Error::FDO(f) => {
            let name = zbus::DBusError::name(&**f).to_string();
            if name.ends_with(".ServiceUnknown") || name.ends_with(".NameHasNoOwner") {
                format!("{service} n'est pas disponible.")
            } else if name.ends_with(".AccessDenied") || name.ends_with(".AuthFailed") {
                format!("{service} a refusé l'accès.")
            } else {
                zbus::DBusError::description(&**f).unwrap_or("erreur D-Bus").to_string()
            }
        }
        zbus::Error::MethodError(name, detail, _) => detail.clone().unwrap_or_else(|| name.to_string()),
        other => format!("{service} : {other}"),
    }
}

const SERVICE: &str = "L'agent Osmose (osmosed)";

fn err(e: zbus::Error) -> Fail {
    Fail::Msg(sanitize(&dbus_message(&e, SERVICE)))
}

/// Connexion au bus de session et proxy de l'assistant.
pub async fn connect() -> Res<AssistantProxy<'static>> {
    let conn = zbus::Connection::session().await.map_err(|e| {
        Fail::Msg(format!(
            "bus de session introuvable ({e}). Lancez osm depuis votre session utilisateur (connexion SSH ou terminal du bureau)."
        ))
    })?;
    AssistantProxy::new(&conn).await.map_err(err)
}

fn parse<T: serde::de::DeserializeOwned>(json: &str) -> Res<T> {
    serde_json::from_str(json).map_err(|_| Fail::Msg("réponse inattendue de l'agent Osmose.".into()))
}

/// Réglages IA (lecture seule ; `osmosed` crée le fichier au besoin).
pub fn ai_settings() -> AiSettings {
    osmosed::config::read_small(&osmose_proto::paths::ai_settings_file())
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

/// Statut local d'un fournisseur (fichiers d'identifiants de l'utilisateur).
async fn local_status(kind: ProviderKind) -> LinkStatus {
    osmose_ai::build_provider(kind, &ai_settings()).status().await
}

// ---------------------------------------------------------------- affichage

pub fn status_text(st: &LinkStatus) -> String {
    let mut s = if st.linked {
        let label = st.provider.map(|p| p.label_fr()).unwrap_or("Compte IA");
        match &st.account_label {
            Some(a) => format!("Compte IA actif : {label} ({}).", sanitize(a)),
            None => format!("Compte IA actif : {label}."),
        }
    } else {
        "Aucun compte IA n'est lié.".to_string()
    };
    if let Some(d) = st.detail.as_deref().filter(|d| !d.is_empty()) {
        s.push('\n');
        s.push_str(&sanitize(d));
    }
    if !st.linked {
        s.push_str("\nPour en lier un : osm login chatgpt | claude | claude-console | openai | anthropic");
    }
    s
}

fn usage_fr(u: UsageKind) -> &'static str {
    match u {
        UsageKind::Office => "bureautique",
        UsageKind::Development => "développement",
        UsageKind::Design => "graphisme",
        UsageKind::ServerAdmin => "administration de serveur",
        UsageKind::WindowsApps => "applications Windows",
        UsageKind::Learning => "apprentissage",
        UsageKind::Other => "autre",
    }
}

pub fn profile_text(p: &Profile) -> String {
    let usage = if p.usage.is_empty() {
        "non précisés".to_string()
    } else {
        p.usage.iter().map(|u| usage_fr(*u)).collect::<Vec<_>>().join(", ")
    };
    let skill = match p.skill {
        SkillLevel::Beginner => "débutant",
        SkillLevel::Intermediate => "intermédiaire",
        SkillLevel::Expert => "expert",
    };
    let theme = match p.theme {
        Theme::Light => "clair",
        Theme::Dark => "sombre",
        Theme::Auto => "automatique",
    };
    let favorites = if p.favorites.is_empty() { "aucun".to_string() } else { p.favorites.join(", ") };
    let mut s = format!(
        "Langue : {}\nUsages : {usage}\nNiveau : {skill}\nThème : {theme}\nTaille du texte : {:.0} %\nFavoris : {favorites}\nAccueil terminé : {}",
        p.language,
        p.font_scale * 100.0,
        if p.onboarded { "oui" } else { "non" }
    );
    if p.notes.is_empty() {
        s.push_str("\nNotes mémorisées : aucune");
    } else {
        s.push_str("\nNotes mémorisées :");
        for n in &p.notes {
            s.push_str("\n  - ");
            s.push_str(n);
        }
    }
    sanitize(&s)
}

/// Données réservées à l'utilisateur (ex. configuration WireGuard + QR code).
pub fn user_only_text(payload: &Value) -> String {
    if let Some(conf) = payload.get("config").and_then(Value::as_str) {
        let name = payload.get("filename").and_then(Value::as_str).unwrap_or("osmose.conf");
        let mut s = format!(
            "Fichier de connexion « {} » (secret : ne le partagez pas) :\n\n{}\n",
            sanitize(name),
            sanitize(conf.trim_end())
        );
        if let Some(q) = payload.get("qr_utf8").and_then(Value::as_str) {
            s.push_str("\nQR code à scanner avec l'application WireGuard :\n");
            s.push_str(&sanitize(q));
        }
        s
    } else {
        sanitize(&serde_json::to_string_pretty(payload).unwrap_or_default())
    }
}

// ---------------------------------------------------------------- commandes simples

pub async fn status() -> Res {
    let proxy = connect().await?;
    let st: LinkStatus = parse(&proxy.link_status().await.map_err(err)?)?;
    println!("{}", status_text(&st));
    Ok(())
}

pub async fn use_provider(kind: ProviderKind) -> Res {
    let proxy = connect().await?;
    let st: LinkStatus = parse(&proxy.set_active_provider(kind.as_str()).await.map_err(err)?)?;
    println!("{}", status_text(&st));
    Ok(())
}

pub async fn logout(kind: Option<ProviderKind>) -> Res {
    let proxy = connect().await?;
    let kind = match kind {
        Some(k) => k,
        None => {
            let st: LinkStatus = parse(&proxy.link_status().await.map_err(err)?)?;
            match st.provider.filter(|_| st.linked) {
                Some(k) => k,
                None => {
                    println!("Aucun compte IA n'est lié.");
                    return Ok(());
                }
            }
        }
    };
    let _: LinkStatus = parse(&proxy.logout(kind.as_str()).await.map_err(err)?)?;
    println!("Compte « {} » délié.", kind.label_fr());
    let st: LinkStatus = parse(&proxy.link_status().await.map_err(err)?)?;
    if st.linked {
        println!("{}", status_text(&st));
    }
    Ok(())
}

pub async fn profile_show() -> Res {
    let proxy = connect().await?;
    let p: Profile = parse(&proxy.get_profile().await.map_err(err)?)?;
    println!("{}", profile_text(&p));
    Ok(())
}

pub async fn profile_reset() -> Res {
    if !term::confirm("Revenir au profil par défaut (préférences, favoris et notes effacés) ?").await {
        return Err(Fail::Cancelled);
    }
    let proxy = connect().await?;
    let json = serde_json::to_string(&Profile::default()).map_err(|e| Fail::Msg(e.to_string()))?;
    proxy.set_profile(&json).await.map_err(err)?;
    println!("Profil réinitialisé. L'accueil sera proposé à la prochaine ouverture de l'assistant.");
    Ok(())
}

// ---------------------------------------------------------------- connexion

/// Affiche le résultat d'une connexion réussie et le compte actif.
async fn report_linked(proxy: &AssistantProxy<'_>, kind: ProviderKind, st: &LinkStatus) -> Res {
    match &st.account_label {
        Some(a) => println!("Compte lié : {} ({}).", kind.label_fr(), sanitize(a)),
        None => println!("Compte lié : {}.", kind.label_fr()),
    }
    // `link_status` choisit ce compte comme actif s'il n'y en avait pas, et signale le
    // changement aux autres clients (porte d'accès du bureau).
    let mut active: LinkStatus = parse(&proxy.link_status().await.map_err(err)?)?;
    if !active.linked {
        // Le compte actif enregistré n'est plus lié (ex. session expirée) : celui qui vient
        // d'être connecté le remplace, comme après une connexion suivie par osmosed.
        if let Ok(json) = proxy.set_active_provider(kind.as_str()).await {
            active = parse(&json)?;
        }
    }
    if active.linked && active.provider != Some(kind) {
        let other = active.provider.map(|p| p.label_fr()).unwrap_or("un autre compte");
        println!("Le compte actif reste « {other} ». Pour utiliser celui-ci : osm use {}", short_name(kind));
    }
    Ok(())
}

pub async fn login(kind: ProviderKind, import: Option<&Path>) -> Res {
    if let Some(path) = import {
        return import_chatgpt(kind, path).await;
    }
    let proxy = connect().await?;
    // Abonnement avant `start_login` : aucun changement d'état ne peut être manqué.
    let mut changes = proxy.receive_link_changed().await.map_err(err)?;
    let challenge: LoginChallenge = parse(&proxy.start_login(kind.as_str()).await.map_err(err)?)?;
    if let Some(argv) = challenge.terminal_command.clone() {
        return terminal_flow(&proxy, kind, &challenge, argv).await;
    }
    if challenge.callback_port.is_some() || challenge.accepts_callback_paste {
        return browser_flow(&proxy, kind, &challenge, &mut changes).await;
    }
    if matches!(kind, ProviderKind::OpenaiApiKey | ProviderKind::AnthropicApiKey) {
        return key_flow(&proxy, kind, &challenge).await;
    }
    println!("{}", sanitize(&challenge.instructions_fr));
    if kind == ProviderKind::ClaudeConsole {
        println!("Pour installer « ant » automatiquement : osm claude-console install");
    }
    Err(Fail::Msg("connexion impossible pour le moment.".into()))
}

async fn import_chatgpt(kind: ProviderKind, path: &Path) -> Res {
    if kind != ProviderKind::Chatgpt {
        return Err(Fail::Msg("--import ne concerne que chatgpt.".into()));
    }
    let meta = std::fs::metadata(path).map_err(|e| Fail::Msg(format!("{} : {e}", path.display())))?;
    if !meta.is_file() || meta.len() > MAX_IMPORT {
        return Err(Fail::Msg(format!("{} : fichier d'identifiants invalide.", path.display())));
    }
    let text = std::fs::read_to_string(path).map_err(|e| Fail::Msg(format!("{} : {e}", path.display())))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|_| Fail::Msg("le fichier n'est pas du JSON valide.".into()))?;
    drop(text);
    let provider = osmose_ai::chatgpt::ChatGpt::new(ai_settings());
    let st = provider.import_credentials(value).await.map_err(|e| Fail::Msg(sanitize(&e.to_string())))?;
    if !st.linked {
        return Err(Fail::Msg(sanitize(st.detail.as_deref().unwrap_or("identifiants refusés."))));
    }
    let proxy = connect().await?;
    report_linked(&proxy, kind, &st).await?;
    println!("Pensez à supprimer {} : il contient des jetons d'accès.", path.display());
    Ok(())
}

fn print_login_header(challenge: &LoginChallenge) {
    println!("{}", sanitize(&challenge.instructions_fr));
}

async fn terminal_flow(
    proxy: &AssistantProxy<'_>,
    kind: ProviderKind,
    challenge: &LoginChallenge,
    argv: Vec<String>,
) -> Res {
    print_login_header(challenge);
    let install: Vec<String> = osmose_ai::claude_code::INSTALL_COMMAND.iter().map(|s| s.to_string()).collect();
    let argv = if argv == install {
        crate::install::claude_install().await?;
        let again: LoginChallenge = parse(&proxy.start_login(kind.as_str()).await.map_err(err)?)?;
        match again.terminal_command.clone() {
            Some(a) if a != install => {
                print_login_header(&again);
                a
            }
            _ => return Err(Fail::Msg("le programme « claude » reste introuvable après l'installation.".into())),
        }
    } else {
        argv
    };
    let Some(program) = argv.first().filter(|p| Path::new(p).is_absolute() && Path::new(p).is_file()) else {
        return Err(Fail::Msg("commande de connexion invalide.".into()));
    };
    println!();
    let status = tokio::process::Command::new(program)
        .args(&argv[1..])
        // Ces variables prendraient le pas sur la connexion au compte.
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .status()
        .await
        .map_err(|e| Fail::Msg(format!("{program} : {e}")))?;
    println!();
    let st = local_status(kind).await;
    if st.linked {
        report_linked(proxy, kind, &st).await
    } else if !status.success() {
        Err(Fail::Msg("la connexion a été interrompue ou a échoué.".into()))
    } else {
        let detail = st.detail.unwrap_or_else(|| "compte non lié.".into());
        Err(Fail::Msg(format!("la connexion n'a pas abouti : {}", sanitize(&detail))))
    }
}

async fn browser_flow(
    proxy: &AssistantProxy<'_>,
    kind: ProviderKind,
    challenge: &LoginChallenge,
    changes: &mut osmose_proto::dbus::LinkChangedStream,
) -> Res {
    print_login_header(challenge);
    if let Some(url) = &challenge.authorize_url {
        println!("\nAdresse à ouvrir dans un navigateur :\n{}\n", sanitize(url));
        if let Some(q) = term::qr(url) {
            println!("{q}");
        }
    }
    if let Some(port) = challenge.callback_port {
        let user =
            nix::unistd::User::from_uid(nix::unistd::getuid()).ok().flatten().map(|u| u.name).unwrap_or_default();
        if let Some(hint) = term::ssh_tunnel_hint(std::env::var("SSH_CONNECTION").ok().as_deref(), &user, port) {
            println!(
                "Vous êtes connecté par SSH : pour que le navigateur de votre ordinateur puisse revenir ici, \
                 lancez d'abord sur votre ordinateur :\n  {hint}\n"
            );
        }
    }
    if challenge.accepts_callback_paste {
        println!("{}", paste_hint(challenge.callback_port));
    }
    println!("En attente de la connexion… (Ctrl-C pour abandonner)");
    let deadline = tokio::time::sleep(LOGIN_WAIT);
    tokio::pin!(deadline);
    let mut stdin_open = challenge.accepts_callback_paste;
    loop {
        tokio::select! {
            change = changes.next() => {
                let Some(change) = change else {
                    return Err(Fail::Msg("connexion à l'agent Osmose perdue.".into()));
                };
                let payload: Option<LinkStatus> = change.args().ok().and_then(|a| serde_json::from_str(a.status_json()).ok());
                let st = match payload {
                    Some(st) if st.linked && st.provider == Some(kind) => st,
                    _ => local_status(kind).await,
                };
                if st.linked {
                    println!();
                    return report_linked(proxy, kind, &st).await;
                }
            }
            line = term::read_line(), if stdin_open => {
                let Some(line) = line else {
                    stdin_open = false;
                    continue;
                };
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                match proxy.complete_login(kind.as_str(), line).await {
                    Ok(json) => {
                        let st: LinkStatus = parse(&json)?;
                        if st.linked {
                            return report_linked(proxy, kind, &st).await;
                        }
                        eprintln!("Connexion non terminée : {}", sanitize(st.detail.as_deref().unwrap_or("réessayez.")));
                    }
                    Err(e) => eprintln!("Adresse refusée : {}", sanitize(&dbus_message(&e, SERVICE))),
                }
            }
            _ = &mut deadline => return Err(Fail::Msg("délai de connexion dépassé ; relancez « osm login ».".into())),
            _ = tokio::signal::ctrl_c() => return Err(Fail::Interrupted),
        }
    }
}

/// Consigne pour l'adresse de retour à coller (toujours 127.0.0.1, jamais « localhost »).
fn paste_hint(port: Option<u16>) -> String {
    let port = port.map(|p| p.to_string()).unwrap_or_else(|| "…".into());
    format!(
        "La connexion se termine toute seule après l'autorisation. Si le navigateur affiche ensuite une page \
         d'erreur (adresse http://127.0.0.1:{port}/auth/callback?…), copiez cette adresse complète et collez-la ici."
    )
}

async fn key_flow(proxy: &AssistantProxy<'_>, kind: ProviderKind, challenge: &LoginChallenge) -> Res {
    print_login_header(challenge);
    if let Some(url) = &challenge.authorize_url {
        println!("Page de création de clé : {}", sanitize(url));
    }
    let key = match term::read_secret("Clé API (saisie masquée) : ").await {
        Ok(Some(k)) => k,
        Ok(None) => return Err(Fail::Msg("aucune clé saisie.".into())),
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Err(Fail::Interrupted),
        Err(e) => return Err(Fail::Msg(e.to_string())),
    };
    let res = proxy.complete_login(kind.as_str(), &key).await;
    // Effacement de la copie locale de la clé.
    let mut bytes = key.into_bytes();
    bytes.fill(0);
    drop(bytes);
    let st: LinkStatus = parse(&res.map_err(err)?)?;
    if !st.linked {
        return Err(Fail::Msg(sanitize(st.detail.as_deref().unwrap_or("clé refusée."))));
    }
    report_linked(proxy, kind, &st).await
}

// ---------------------------------------------------------------- questions

/// Fin d'une requête suivie par [`run_request`].
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done,
    Failed(String),
}

/// Suivi de l'affichage : une ligne de texte de l'assistant est-elle en cours ?
#[derive(Default)]
struct Printer {
    mid_line: bool,
    printed: bool,
}

impl Printer {
    fn text(&mut self, t: &str) {
        let t = sanitize(t);
        if t.is_empty() {
            return;
        }
        let mut out = std::io::stdout();
        let _ = write!(out, "{t}");
        let _ = out.flush();
        self.mid_line = !t.ends_with('\n');
        self.printed = true;
    }
    fn break_line(&mut self) {
        if self.mid_line {
            println!();
            self.mid_line = false;
        }
    }
    fn note(&mut self, t: &str) {
        self.break_line();
        eprintln!("  · {}", sanitize(t));
    }
}

/// La requête est perdue : osmosed s'est arrêté (ou a redémarré) pendant son traitement.
pub const AGENT_LOST: &str =
    "l'agent Osmose (osmosed) s'est arrêté ou a redémarré pendant la demande ; elle est perdue, relancez-la.";

/// Pose `prompt` dans `conversation` et affiche la réponse au fil de l'eau. Les propositions
/// d'action de cette requête sont soumises à l'utilisateur ([o/N]) ; Ctrl-C annule la requête.
/// Si osmosed quitte le bus avant la fin, la requête échoue ([`AGENT_LOST`]) au lieu d'attendre
/// indéfiniment un signal qui ne viendra plus.
pub async fn run_request(proxy: &AssistantProxy<'_>, conversation: &str, prompt: &str) -> Res<Outcome> {
    // Abonnements avant `ask` : aucun signal ni changement de propriétaire ne peut être manqué.
    let mut owners = proxy.inner().receive_owner_changed().await.map_err(err)?;
    // Un seul flux pour tous les signaux : leur ordre d'émission est conservé.
    let mut signals = proxy.inner().receive_all_signals().await.map_err(err)?;
    let rid = proxy.ask(conversation, prompt, "cli").await.map_err(err)?;
    // Processus qui a accepté la demande (l'appel a pu le démarrer par activation D-Bus : son
    // arrivée sur le bus n'est pas un redémarrage).
    let owner = match current_owner(proxy).await {
        Some(o) => o,
        None => return Ok(Outcome::Failed(AGENT_LOST.into())),
    };
    let mut out = Printer::default();
    loop {
        let msg = tokio::select! {
            m = signals.next() => m,
            change = owners.next() => {
                match change {
                    Some(Some(new)) if new.as_str() == owner => continue,
                    _ => {
                        out.break_line();
                        return Ok(Outcome::Failed(AGENT_LOST.into()));
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                let _ = proxy.cancel(&rid).await;
                out.break_line();
                return Err(Fail::Interrupted);
            }
        };
        let Some(msg) = msg else {
            out.break_line();
            return Ok(Outcome::Failed("connexion à l'agent Osmose perdue.".into()));
        };
        let header = msg.header();
        let Some(member) = header.member().map(|m| m.to_string()) else { continue };
        let Ok((req, payload)) = msg.body().deserialize::<(String, String)>() else { continue };
        if req != rid {
            continue;
        }
        match member.as_str() {
            "Delta" => out.text(&payload),
            "ToolActivity" => out.note(&payload),
            "UserOnly" => {
                out.break_line();
                match serde_json::from_str::<Value>(&payload) {
                    Ok(v) => println!("\n{}\n", user_only_text(&v)),
                    Err(_) => eprintln!("(données réservées illisibles)"),
                }
            }
            "ToolProposal" => {
                let Ok(p) = serde_json::from_str::<ToolProposal>(&payload) else { continue };
                // Les propositions externes (osmose-mcp) rattachées à cette requête viennent
                // aussi de la question posée ici : le terminal peut y répondre.
                if !matches!(p.origin, ProposalOrigin::Cli | ProposalOrigin::External) {
                    continue;
                }
                out.break_line();
                eprintln!("\nAction proposée : {}", sanitize(&p.summary_fr));
                let approved = tokio::select! {
                    a = term::confirm("Autoriser cette action ?") => a,
                    _ = tokio::signal::ctrl_c() => {
                        let _ = proxy.cancel(&rid).await;
                        eprintln!();
                        return Err(Fail::Interrupted);
                    }
                };
                if let Err(e) = proxy.confirm(&rid, &p.proposal_id, approved).await {
                    eprintln!("Réponse non prise en compte : {}", sanitize(&dbus_message(&e, SERVICE)));
                } else if !approved {
                    eprintln!("Action refusée.");
                }
            }
            "Done" => {
                if !out.printed {
                    out.text(&payload);
                }
                out.break_line();
                return Ok(Outcome::Done);
            }
            "Failed" => {
                out.break_line();
                return Ok(Outcome::Failed(payload));
            }
            _ => {}
        }
    }
}

/// Nom unique du processus qui fournit actuellement l'assistant.
async fn current_owner(proxy: &AssistantProxy<'_>) -> Option<String> {
    let dbus = zbus::fdo::DBusProxy::new(proxy.inner().connection()).await.ok()?;
    let name = proxy.inner().destination().clone();
    dbus.get_name_owner(name).await.ok().map(|o| o.to_string())
}

pub async fn ask(question: &[String], conversation: &str, new: bool) -> Res {
    if !osmosed::history::valid_conversation_id(conversation) {
        return Err(Fail::Msg("identifiant de conversation invalide (lettres, chiffres, « . », « _ », « - »).".into()));
    }
    let prompt = question.join(" ");
    if prompt.trim().is_empty() {
        return Err(Fail::Msg("question vide.".into()));
    }
    let proxy = connect().await?;
    if new {
        proxy.reset_conversation(conversation).await.map_err(err)?;
    }
    match run_request(&proxy, conversation, &prompt).await? {
        Outcome::Done => Ok(()),
        Outcome::Failed(m) => Err(Fail::Msg(sanitize(&m))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_texts() {
        let st = LinkStatus {
            linked: true,
            provider: Some(ProviderKind::Chatgpt),
            account_label: Some("o***@example.org".into()),
            detail: None,
        };
        assert_eq!(status_text(&st), "Compte IA actif : Continuer avec ChatGPT (o***@example.org).");
        let none = LinkStatus { detail: Some("Session expirée\x1b[2J".into()), ..Default::default() };
        let t = status_text(&none);
        assert!(t.starts_with("Aucun compte IA n'est lié.\nSession expirée[2J\n"), "{t}");
        assert!(t.contains("osm login chatgpt"));
    }

    #[test]
    fn profile_is_shown_in_french() {
        let p = Profile {
            usage: vec![UsageKind::Office, UsageKind::WindowsApps],
            font_scale: 1.25,
            notes: vec!["Préfère LibreOffice".into()],
            ..Profile::default()
        };
        let t = profile_text(&p);
        assert!(t.contains("Langue : fr"));
        assert!(t.contains("Usages : bureautique, applications Windows"));
        assert!(t.contains("Taille du texte : 125 %"));
        assert!(t.contains("Thème : automatique"));
        assert!(t.contains("Accueil terminé : non"));
        assert!(t.contains("  - Préfère LibreOffice"));
    }

    #[test]
    fn user_only_payload_shows_config_and_qr() {
        let v = json!({
            "filename": "osmose-telephone.conf",
            "config": "[Interface]\nPrivateKey = abc\n",
            "qr_utf8": "▀▄█\n",
            "qr_svg": "<svg/>"
        });
        let t = user_only_text(&v);
        assert!(t.contains("« osmose-telephone.conf »"));
        assert!(t.contains("[Interface]\nPrivateKey = abc"));
        assert!(t.contains("▀▄█"));
        assert!(!t.contains("<svg"));
        let other = user_only_text(&json!({"x": "\x1b]0;titre\x07"}));
        assert!(!other.contains('\x1b'));
    }

    #[test]
    fn paste_hint_names_the_loopback_address() {
        let h = paste_hint(Some(1455));
        assert!(h.contains("http://127.0.0.1:1455/auth/callback?…"), "{h}");
        assert!(!h.contains("localhost"));
        assert!(paste_hint(None).contains("http://127.0.0.1:…/auth/callback"));
    }

    #[test]
    fn dbus_errors_are_readable() {
        let e = zbus::Error::FDO(Box::new(zbus::fdo::Error::InvalidArgs("Demande vide.".into())));
        assert_eq!(dbus_message(&e, SERVICE), "Demande vide.");
        let e = zbus::Error::FDO(Box::new(zbus::fdo::Error::ServiceUnknown("x".into())));
        assert_eq!(dbus_message(&e, SERVICE), "L'agent Osmose (osmosed) n'est pas disponible.");
    }
}
