//! Actions système directes via le broker (org.osmose.Broker1, bus système), après
//! confirmation dans le terminal.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use osmose_proto::broker::{ActionResult, BrokerAction};
use osmose_proto::dbus::BrokerProxy;
use serde_json::Value;

use crate::assistant::{dbus_message, user_only_text};
use crate::term::{self, sanitize};
use crate::{Fail, Res};

pub const PASSWD: &str = "/usr/bin/passwd";
pub const SUDO: &str = "/usr/bin/sudo";
/// Assistant root du PREMIER mot de passe (paquet osmose-base) : seule règle sudo sans mot
/// de passe de l'image (`/etc/sudoers.d/50-osmose`, membres d'osmose-admin, sans argument).
/// Il lit le mot de passe deux fois (10 à 256 caractères), n'agit que sur le compte appelant
/// (`SUDO_UID`) et refuse dès qu'un mot de passe existe. Sorties : 0 défini, 1 erreur
/// (message français sur stderr), 2 usage.
pub const OSMOSE_PASSWD: &str = "/usr/sbin/osmose-passwd";
/// Ce que l'utilisateur tape pour le premier mot de passe (sudo trouve `/usr/sbin` grâce à
/// `secure_path`) puis, une fois un mot de passe défini, pour le changer.
pub const FIRST_PASSWORD_HINT: &str = "sudo osmose-passwd";
pub const CHANGE_PASSWORD_HINT: &str = "passwd";
const SERVICE: &str = "Le service système d'Osmose (osmose-broker)";

pub async fn connect() -> Result<BrokerProxy<'static>, String> {
    let conn = zbus::Connection::system().await.map_err(|e| format!("bus système introuvable : {e}"))?;
    BrokerProxy::new(&conn).await.map_err(|e| dbus_message(&e, SERVICE))
}

/// Exécute une action validée et renvoie son résultat (les erreurs deviennent `ok=false`).
pub async fn execute(proxy: &BrokerProxy<'_>, action: &BrokerAction) -> ActionResult {
    if let Err(e) = action.validate() {
        return ActionResult::err(e.0);
    }
    let Ok(json) = serde_json::to_string(action) else {
        return ActionResult::err("action impossible à encoder");
    };
    match proxy.execute(&json).await {
        Ok(reply) => serde_json::from_str(&reply).unwrap_or_else(|_| ActionResult::err("réponse inattendue du broker")),
        Err(e) => ActionResult::err(dbus_message(&e, SERVICE)),
    }
}

/// Valide, fait confirmer (actions modifiantes) puis exécute ; affiche le message du broker.
async fn run(action: BrokerAction, warning: Option<&str>) -> Res<ActionResult> {
    action.validate().map_err(|e| Fail::Msg(e.0))?;
    if action.is_mutating() {
        println!("Action : {}", action.describe_fr());
        if let Some(w) = warning {
            println!("{w}");
        }
        if !term::confirm("Confirmer ?").await {
            return Err(Fail::Cancelled);
        }
    }
    let proxy = connect().await.map_err(Fail::Msg)?;
    if action.is_mutating() {
        println!("En cours…");
    }
    let r = execute(&proxy, &action).await;
    if r.ok {
        println!("{}", sanitize(&r.message));
        Ok(r)
    } else {
        Err(Fail::Msg(sanitize(&r.message)))
    }
}

pub async fn packages(install: bool, packages: Vec<String>) -> Res {
    let action =
        if install { BrokerAction::PackagesInstall { packages } } else { BrokerAction::PackagesRemove { packages } };
    run(action, None).await.map(drop)
}

pub async fn wine_install() -> Res {
    run(BrokerAction::WineInstall {}, None).await.map(drop)
}

pub async fn remote_list() -> Res {
    let r = run(BrokerAction::RemoteListDevices {}, None).await?;
    if let Some(lock) = r.data.as_ref().and_then(|d| d.get("ssh_lockdown")).and_then(Value::as_bool) {
        println!("SSH limité au tunnel WireGuard : {}", if lock { "oui" } else { "non" });
    }
    Ok(())
}

pub async fn remote_revoke(name: String) -> Res {
    run(BrokerAction::RemoteRevokeDevice { name }, None).await.map(drop)
}

pub async fn remote_lockdown(enabled: bool) -> Res {
    let warning = enabled.then_some(
        "Attention : SSH ne sera plus joignable que depuis un appareil WireGuard actif. \
         Vérifiez d'abord qu'un appareil se connecte bien, sinon vous perdrez l'accès SSH.",
    );
    run(BrokerAction::RemoteLockdown { enabled }, warning).await.map(drop)
}

pub async fn remote_add_device(name: String, output: Option<PathBuf>) -> Res {
    if let Some(out) = &output {
        check_output(out).map_err(Fail::Msg)?;
    }
    let r = run(BrokerAction::RemoteAddDevice { name }, None).await?;
    let Some(user_only) = r.user_only.as_ref() else {
        return Err(Fail::Msg("le fichier de connexion n'a pas été renvoyé.".into()));
    };
    println!("\n{}\n", user_only_text(user_only));
    if let (Some(out), Some(conf)) = (&output, user_only.get("config").and_then(Value::as_str)) {
        osmosed::config::write_atomic(out, conf.as_bytes(), 0o600)
            .map_err(|e| Fail::Msg(format!("{} : {e}", out.display())))?;
        println!("Fichier de connexion enregistré dans {} (lisible par vous seul).", out.display());
    }
    println!(
        "Sur l'appareil : importez ce fichier (ou scannez le QR code) dans l'application WireGuard, activez le tunnel, \
         puis ouvrez un client de bureau à distance (RDP) vers {} avec votre nom d'utilisateur et votre mot de passe.",
        osmose_proto::paths::WG_SERVER_ADDR
    );
    ensure_password().await;
    Ok(())
}

/// Le fichier de sortie doit être dans un dossier existant et ne pas être un dossier.
pub fn check_output(path: &Path) -> Result<(), String> {
    if path.file_name().is_none() || path.is_dir() {
        return Err(format!("{} : indiquez un nom de fichier.", path.display()));
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !parent.is_dir() {
        return Err(format!("{} : dossier inexistant.", parent.display()));
    }
    Ok(())
}

/// État du mot de passe d'après `passwd -S` (2e champ).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordState {
    Usable,
    Locked,
    Missing,
}

pub fn parse_passwd_status(out: &str) -> Option<PasswordState> {
    match out.lines().next()?.split_whitespace().nth(1)? {
        "P" | "PS" => Some(PasswordState::Usable),
        "L" | "LK" => Some(PasswordState::Locked),
        "NP" => Some(PasswordState::Missing),
        _ => None,
    }
}

/// Commande qui définit le premier mot de passe du compte courant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordPlan {
    /// Programme (chemin absolu) puis arguments ; aucun nom de compte n'est transmis.
    pub argv: Vec<&'static str>,
    /// Commande à taper soi-même (message d'aide).
    pub hint: &'static str,
}

/// Que faire selon l'état du mot de passe (`passwd -S`) ? `None` : rien (mot de passe
/// utilisable, ou état inconnu).
///
/// Compte ordinaire : l'image n'accorde plus sudo sans mot de passe, sauf pour
/// `osmose-passwd` (sans argument). `-n` : sudo ne demande jamais de mot de passe (le compte
/// n'en a pas) ; s'il en faudrait un (compte hors d'osmose-admin), il échoue aussitôt.
/// root : `passwd` directement.
pub fn password_plan(state: Option<PasswordState>, root: bool) -> Option<PasswordPlan> {
    if !matches!(state, Some(PasswordState::Locked | PasswordState::Missing)) {
        return None;
    }
    Some(if root {
        PasswordPlan { argv: vec![PASSWD], hint: CHANGE_PASSWORD_HINT }
    } else {
        PasswordPlan { argv: vec![SUDO, "-n", OSMOSE_PASSWD], hint: FIRST_PASSWORD_HINT }
    })
}

/// Le bureau à distance demande le mot de passe du compte : s'il n'y en a pas (ou s'il est
/// verrouillé, cas des comptes créés avec une clé SSH seule), propose d'en définir un.
async fn ensure_password() {
    let Ok(out) = tokio::process::Command::new(PASSWD)
        .arg("-S")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .await
    else {
        return;
    };
    let state = parse_passwd_status(&String::from_utf8_lossy(&out.stdout));
    let root = nix::unistd::geteuid().is_root();
    let Some(plan) = password_plan(state, root) else {
        return;
    };
    let user = nix::unistd::User::from_uid(nix::unistd::getuid()).ok().flatten().map(|u| u.name).unwrap_or_default();
    println!(
        "\nLa connexion au bureau à distance demande le mot de passe de votre compte « {} », qui n'en a pas encore \
         (ou dont le mot de passe est verrouillé).",
        sanitize(&user)
    );
    let hint = plan.hint;
    let available = plan.argv.iter().all(|p| !p.starts_with('/') || Path::new(p).exists());
    if !std::io::stdin().is_terminal() || !available {
        println!("Définissez-en un avec : {hint}");
        return;
    }
    if !term::confirm(&format!("Définir un mot de passe maintenant ({hint}) ?")).await {
        println!("Vous pourrez le faire plus tard avec : {hint}");
        return;
    }
    // Entrée, sortie et erreurs héritées : osmose-passwd (ou passwd) lit le mot de passe sur
    // le terminal, sans écho, et affiche lui-même ses erreurs en français.
    let Some((program, args)) = plan.argv.split_first() else {
        return;
    };
    match tokio::process::Command::new(program).args(args).status().await {
        Ok(s) if s.success() => {
            println!("Mot de passe défini. Pour le changer plus tard : {CHANGE_PASSWORD_HINT}");
        }
        _ => println!("Le mot de passe n'a pas été défini. Réessayez avec : {hint}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn passwd_status_parsing() {
        assert_eq!(parse_passwd_status("alice P 2026-11-02 0 99999 7 -1\n"), Some(PasswordState::Usable));
        assert_eq!(parse_passwd_status("alice L 2026-11-02 0 99999 7 -1\n"), Some(PasswordState::Locked));
        assert_eq!(parse_passwd_status("alice NP 2026-11-02 0 99999 7 -1\n"), Some(PasswordState::Missing));
        assert_eq!(parse_passwd_status("alice LK 2026-11-02 0 99999 7 -1"), Some(PasswordState::Locked));
        assert_eq!(parse_passwd_status("alice PS 2026-11-02"), Some(PasswordState::Usable));
        assert_eq!(parse_passwd_status(""), None);
        assert_eq!(parse_passwd_status("alice ?"), None);
    }

    #[test]
    fn first_password_goes_through_osmose_passwd() {
        // Compte ordinaire sans mot de passe ou verrouillé : seule la règle sudo d'osmose-passwd
        // (sans argument, sans nom de compte) est utilisée, jamais `sudo passwd <compte>`.
        for state in [PasswordState::Locked, PasswordState::Missing] {
            let plan = password_plan(Some(state), false).unwrap();
            assert_eq!(plan.argv, ["/usr/bin/sudo", "-n", "/usr/sbin/osmose-passwd"]);
            assert_eq!(plan.hint, "sudo osmose-passwd");
            assert!(!plan.argv.contains(&PASSWD));
            // root : passwd directement.
            let plan = password_plan(Some(state), true).unwrap();
            assert_eq!(plan.argv, ["/usr/bin/passwd"]);
            assert_eq!(plan.hint, "passwd");
        }
        // Mot de passe utilisable ou état inconnu : rien à proposer.
        assert_eq!(password_plan(Some(PasswordState::Usable), false), None);
        assert_eq!(password_plan(None, false), None);
        assert_eq!(password_plan(None, true), None);
    }

    #[test]
    fn output_file_checks_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        assert!(check_output(dir.path()).is_err());
        assert!(check_output(&dir.path().join("absent/x.conf")).is_err());
        let out = dir.path().join("telephone.conf");
        check_output(&out).unwrap();
        osmosed::config::write_atomic(&out, b"[Interface]\nPrivateKey = x\n", 0o600).unwrap();
        let meta = std::fs::metadata(&out).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        // Remplacement d'un fichier existant plus permissif : le résultat reste 0600.
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o644)).unwrap();
        osmosed::config::write_atomic(&out, b"autre", 0o600).unwrap();
        assert_eq!(std::fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&out).unwrap(), b"autre");
    }

    #[test]
    fn invalid_actions_never_reach_the_broker() {
        // `run` valide avant toute question et toute connexion : un nom invalide est refusé
        // immédiatement, en français.
        let a = BrokerAction::PackagesInstall { packages: vec!["vim; reboot".into()] };
        let e = a.validate().unwrap_err();
        assert!(!e.0.is_empty());
        let a = BrokerAction::RemoteAddDevice { name: "Mon Téléphone".into() };
        assert!(a.validate().unwrap_err().0.contains("Nom d'appareil invalide"));
    }
}
