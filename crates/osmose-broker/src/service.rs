//! Interface D-Bus `org.osmose.Broker1` (contrat : `osmose_proto::dbus::BrokerProxy`).
//!
//! Chaîne de traitement d'`Execute` :
//! taille ≤ 64 Kio → désérialisation stricte → `validate()` → refus de `WineFixApply` →
//! polkit (`system-bus-name` de l'émetteur, `polkit_class().action_id()`, `flags = 0`) →
//! lecture du journal réservée à qui peut le lire soi-même → verrou (une action modifiante
//! à la fois) → exécuteur dans un fil bloquant → audit.
//!
//! L'audit indique l'uid, le PID et l'exécutable de l'appelant : polkit autorise tout
//! processus d'un membre d'osmose-admin (voir `50-osmose.rules`), le journal permet au
//! moins de repérer un appel qui ne vient pas d'osmosed, d'osm ou d'osmose-mcp.
//!
//! Les erreurs sont renvoyées comme `ActionResult { ok: false }` (jamais d'erreur D-Bus).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use osmose_proto::broker::{ActionResult, BrokerAction};
use osmose_proto::dbus::BROKER_BUS_NAME;
use serde_json::json;
use zbus::Connection;
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::message::Header;

use crate::actions::{self, Ctx};
use crate::config::Config;
use crate::log::{self, Level};
use crate::polkit::{self, Decision};
use crate::runner::CommandRunner;

/// Taille maximale d'une action JSON.
pub const MAX_ACTION_JSON: usize = 64 * 1024;

/// Drapeaux de prise du nom `org.osmose.Broker1` : `DO_NOT_QUEUE` seul.
///
/// Les drapeaux par défaut de zbus (`ALLOW_REPLACEMENT | REPLACE_EXISTING | DO_NOT_QUEUE`,
/// ceux de `Connection::request_name` comme de `connection::Builder::name`, qui ne fait que
/// garantir `DO_NOT_QUEUE`) laisseraient une seconde instance prendre le nom à la première,
/// au milieu d'une action modifiante : les appels suivants iraient à la seconde, sans verrou
/// commun. Ici, ni remplacement (dans un sens ou dans l'autre), ni file d'attente.
pub fn name_flags() -> RequestNameFlags {
    RequestNameFlags::DO_NOT_QUEUE
}

/// Prend le nom `org.osmose.Broker1` sur une connexion où le service est **déjà publié**
/// (`serve_at`, sinon des appels arrivés entre-temps seraient perdus).
/// `Ok(false)` : une autre instance le détient ; rien n'est remplacé ni mis en file.
pub async fn claim_name(conn: &Connection) -> zbus::Result<bool> {
    match conn.request_name_with_flags(BROKER_BUS_NAME, name_flags()).await {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(true),
        Ok(RequestNameReply::InQueue) => {
            // Impossible avec DO_NOT_QUEUE ; par prudence, on retire la demande de la file.
            let _ = conn.release_name(BROKER_BUS_NAME).await;
            Ok(false)
        }
        Ok(RequestNameReply::Exists) | Err(zbus::Error::NameTaken) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Suivi de l'activité (arrêt après inactivité).
#[derive(Debug)]
pub struct Activity {
    in_flight: AtomicUsize,
    last: Mutex<Instant>,
}

impl Default for Activity {
    fn default() -> Self {
        Self { in_flight: AtomicUsize::new(0), last: Mutex::new(Instant::now()) }
    }
}

impl Activity {
    pub fn enter(&self) -> ActivityGuard<'_> {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        self.touch();
        ActivityGuard(self)
    }

    fn touch(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    /// Appels en cours.
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    /// Temps écoulé depuis la dernière activité.
    pub fn idle_for(&self) -> Duration {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).elapsed()
    }
}

/// Marqueur d'appel en cours.
pub struct ActivityGuard<'a>(&'a Activity);

impl Drop for ActivityGuard<'_> {
    fn drop(&mut self) {
        self.0.touch();
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Le service broker.
pub struct Broker {
    cfg: Arc<Config>,
    runner: Arc<dyn CommandRunner>,
    mutating: tokio::sync::Mutex<()>,
    activity: Arc<Activity>,
}

/// Identité de l'appelant, telle que la donne le bus (pour l'audit et les contrôles).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Caller {
    pub uid: Option<u32>,
    pub pid: Option<u32>,
    /// Cible de `/proc/<pid>/exe` (indicatif : seulement pour l'audit).
    pub exe: Option<String>,
}

/// Ligne d'audit (journald). Ne contient jamais `user_only`, de clé ni le résultat détaillé.
///
/// `outcome` est un mot sans espace : `debut`, `ok`, `echec`, `invalide`, `refuse`,
/// `refuse_polkit`, `erreur_polkit`.
pub fn audit_line(
    caller: &Caller,
    sender: &str,
    action: Option<&BrokerAction>,
    outcome: &str,
    message: &str,
) -> String {
    let num = |v: Option<u32>| v.map_or_else(|| "?".to_string(), |u| u.to_string());
    let (polkit_id, action_json) = match action {
        Some(a) => (a.polkit_class().action_id(), serde_json::to_string(a).unwrap_or_else(|_| "?".into())),
        None => ("-", "-".to_string()),
    };
    let quote = |s: &str| serde_json::to_string(s).unwrap_or_default();
    log::single_line(&format!(
        "audit uid={} pid={} exe={} sender={} polkit={polkit_id} action={action_json} outcome={outcome} message={}",
        num(caller.uid),
        num(caller.pid),
        quote(caller.exe.as_deref().unwrap_or("?")),
        quote(sender),
        quote(message)
    ))
}

fn audit(caller: &Caller, sender: &str, action: Option<&BrokerAction>, outcome: &str, message: &str) {
    let level = match outcome {
        "ok" => Level::Notice,
        "debut" => Level::Info,
        _ => Level::Warning,
    };
    log::write(level, &audit_line(caller, sender, action, outcome, message));
}

/// Uid, PID et exécutable de l'appelant (demandés au bus, jamais au client).
async fn caller_info(conn: &Connection, sender: &str) -> Caller {
    let Ok(proxy) = zbus::fdo::DBusProxy::new(conn).await else {
        return Caller::default();
    };
    let Ok(name) = zbus::names::BusName::try_from(sender) else {
        return Caller::default();
    };
    let uid = proxy.get_connection_unix_user(name.clone()).await.ok();
    let pid = proxy.get_connection_unix_process_id(name).await.ok();
    let exe =
        pid.and_then(|p| std::fs::read_link(format!("/proc/{p}/exe")).ok().map(|e| e.to_string_lossy().into_owned()));
    Caller { uid, pid, exe }
}

/// Message de refus de la lecture du journal.
pub const JOURNAL_DENIED: &str =
    "Lecture du journal système réservée aux administrateurs (groupes osmose-admin, adm ou systemd-journal).";

/// Désérialisation stricte + validation.
pub fn parse_action(action_json: &str) -> Result<BrokerAction, String> {
    if action_json.len() > MAX_ACTION_JSON {
        return Err("Requête trop volumineuse.".into());
    }
    let action: BrokerAction = serde_json::from_str(action_json)
        .map_err(|e| format!("Action invalide : {}", log::single_line(&e.to_string())))?;
    action.validate().map_err(|e| e.0)?;
    Ok(action)
}

impl Broker {
    pub fn new(cfg: Config, runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            cfg: Arc::new(cfg),
            runner,
            mutating: tokio::sync::Mutex::new(()),
            activity: Arc::new(Activity::default()),
        }
    }

    /// Activité partagée (pour l'arrêt après inactivité).
    pub fn activity(&self) -> Arc<Activity> {
        Arc::clone(&self.activity)
    }

    /// Traitement complet d'`Execute`.
    pub async fn handle_execute(&self, conn: &Connection, sender: Option<&str>, action_json: &str) -> ActionResult {
        let _busy = self.activity.enter();
        let Some(sender) = sender else {
            audit(&Caller::default(), "?", None, "refuse", "émetteur inconnu");
            return ActionResult::err("Appelant inconnu : requête refusée.");
        };
        let caller = caller_info(conn, sender).await;
        let action = match parse_action(action_json) {
            Ok(a) => a,
            Err(e) => {
                audit(&caller, sender, None, "invalide", &e);
                return ActionResult::err(e);
            }
        };
        if matches!(action, BrokerAction::WineFixApply { .. }) {
            let msg = "Les correctifs Wine sont appliqués par osmose-winrun dans la session de l'utilisateur, pas par le broker système.";
            audit(&caller, sender, Some(&action), "refuse", msg);
            return ActionResult::err(msg);
        }
        match polkit::check(conn, sender, action.polkit_class().action_id()).await {
            Ok(Decision::Authorized) => {}
            Ok(Decision::Denied) | Ok(Decision::Challenge) => {
                let msg = if action.is_mutating() {
                    "Action non autorisée : votre compte doit appartenir au groupe osmose-admin."
                } else {
                    "Consultation non autorisée pour votre compte."
                };
                audit(&caller, sender, Some(&action), "refuse_polkit", msg);
                return ActionResult::err(msg);
            }
            Err(e) => {
                let msg = format!("Vérification des droits impossible (polkit : {}).", log::single_line(&e));
                audit(&caller, sender, Some(&action), "erreur_polkit", &msg);
                return ActionResult::err(msg);
            }
        }
        // La classe polkit « read » (partagée avec la liste des appareils et des services en
        // échec) est ouverte aux utilisateurs d'osmose-remote et des sessions locales ; le
        // journal système contient des données réservées à root et aux groupes du journal.
        if matches!(action, BrokerAction::JournalTail { .. }) {
            let reader = self.cfg.journal_reader;
            let allowed = match caller.uid {
                Some(u) => tokio::task::spawn_blocking(move || reader(u)).await.unwrap_or(false),
                None => false,
            };
            if !allowed {
                audit(&caller, sender, Some(&action), "refuse", JOURNAL_DENIED);
                return ActionResult::err(JOURNAL_DENIED);
            }
        }

        let _lock = if action.is_mutating() { Some(self.mutating.lock().await) } else { None };
        if action.is_mutating() {
            audit(&caller, sender, Some(&action), "debut", "");
        }
        let (cfg, runner) = (Arc::clone(&self.cfg), Arc::clone(&self.runner));
        let act = action.clone();
        let result = tokio::task::spawn_blocking(move || {
            let ctx = Ctx { runner: runner.as_ref(), cfg: cfg.as_ref() };
            actions::execute(&ctx, &act)
        })
        .await
        .unwrap_or_else(|_| ActionResult::err("Erreur interne du broker."));
        audit(&caller, sender, Some(&action), if result.ok { "ok" } else { "echec" }, &result.message);
        result
    }

    /// Traitement de `Describe` : validation seule (aucun effet, pas de polkit).
    pub fn handle_describe(&self, action_json: &str) -> ActionResult {
        let _busy = self.activity.enter();
        match parse_action(action_json) {
            Err(e) => ActionResult::err(e),
            Ok(action) => {
                let mut r = ActionResult::ok(action.describe_fr());
                let handled_by =
                    if matches!(action, BrokerAction::WineFixApply { .. }) { "osmose-winrun" } else { "broker" };
                r.data = Some(json!({
                    "polkit_action": action.polkit_class().action_id(),
                    "mutating": action.is_mutating(),
                    "handled_by": handled_by,
                }));
                r
            }
        }
    }
}

fn to_json(r: &ActionResult) -> String {
    serde_json::to_string(r).unwrap_or_else(|_| r#"{"ok":false,"message":"Erreur interne du broker."}"#.into())
}

#[zbus::interface(name = "org.osmose.Broker1")]
impl Broker {
    /// Exécute une action (JSON de `BrokerAction`) ; renvoie le JSON d'`ActionResult`.
    async fn execute(
        &self,
        action_json: &str,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> String {
        let sender = hdr.sender().map(|s| s.as_str().to_string());
        to_json(&self.handle_execute(conn, sender.as_deref(), action_json).await)
    }

    /// Valide une action sans l'exécuter ; renvoie le JSON d'`ActionResult`.
    async fn describe(&self, action_json: &str) -> String {
        to_json(&self.handle_describe(action_json))
    }

    /// `"<version du broker>/<version du contrat>"`.
    #[zbus(property)]
    async fn version(&self) -> String {
        crate::version_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing_is_strict() {
        assert!(parse_action(r#"{"action":"packages_install","packages":["gimp"]}"#).is_ok());
        assert!(parse_action(r#"{"action":"packages_install","packages":["gimp"],"x":1}"#).is_err());
        assert!(parse_action(r#"{"action":"shell","cmd":"id"}"#).is_err());
        let e = parse_action(r#"{"action":"packages_install","packages":["vim; reboot"]}"#).unwrap_err();
        assert!(e.contains("Nom de paquet invalide"), "{e}");
        assert!(parse_action(&"x".repeat(MAX_ACTION_JSON + 1)).unwrap_err().contains("volumineuse"));
        let e = parse_action("{\"action\":\n\"nope\"}").unwrap_err();
        assert!(!e.contains('\n'));
    }

    #[test]
    fn audit_lines_identify_the_caller_and_cannot_be_forged() {
        let caller = Caller { uid: Some(1000), pid: Some(4242), exe: Some("/tmp/x\noutcome=ok".into()) };
        let a = BrokerAction::RemoteLockdown { enabled: false };
        let line = audit_line(&caller, ":1.42", Some(&a), "refuse", "non\nautorisé");
        assert_eq!(
            line,
            r#"audit uid=1000 pid=4242 exe="/tmp/x\noutcome=ok" sender=":1.42" polkit=org.osmose.broker.remote action={"action":"remote_lockdown","enabled":false} outcome=refuse message="non\nautorisé""#
        );
        assert!(!line.contains('\n'));
        let line = audit_line(&Caller::default(), "?", None, "invalide", "");
        assert!(line.starts_with("audit uid=? pid=? exe=\"?\" sender=\"?\" polkit=- action=- "));
    }

    #[test]
    fn name_is_claimed_without_replacement_or_queue() {
        let f = name_flags();
        assert!(f.contains(RequestNameFlags::DO_NOT_QUEUE));
        assert!(!f.contains(RequestNameFlags::REPLACE_EXISTING));
        assert!(!f.contains(RequestNameFlags::ALLOW_REPLACEMENT));
    }

    /// `dbus-daemon` privé (test ignoré s'il est absent).
    struct PrivateBus {
        child: std::process::Child,
        address: String,
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn private_bus(dir: &std::path::Path) -> Option<PrivateBus> {
        use std::io::BufRead;
        let mut child = std::process::Command::new("/usr/bin/dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .arg(format!("--address=unix:path={}", dir.join("bus").display()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take()?).read_line(&mut line).ok()?;
        let address = line.trim().to_string();
        if address.is_empty() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        Some(PrivateBus { child, address })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_instance_neither_takes_nor_queues_for_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let Some(bus) = private_bus(dir.path()) else {
            eprintln!("dbus-daemon indisponible : test ignoré");
            return;
        };
        let connect = || zbus::connection::Builder::address(bus.address.as_str()).build();
        let first = connect().await.unwrap();
        let second = connect().await.unwrap();
        assert!(claim_name(&first).await.unwrap());
        assert!(claim_name(&first).await.unwrap(), "déjà propriétaire");
        assert!(!claim_name(&second).await.unwrap(), "le nom est pris : pas de remplacement");
        let dbus = zbus::fdo::DBusProxy::new(&second).await.unwrap();
        let name = zbus::names::BusName::try_from(BROKER_BUS_NAME).unwrap();
        let owner = dbus.get_name_owner(name.clone()).await.unwrap();
        assert_eq!(owner.as_str(), first.unique_name().unwrap().as_str());
        // Pas de file d'attente : à la libération par la première, personne ne reprend le nom.
        let queued = dbus.list_queued_owners(zbus::names::WellKnownName::try_from(BROKER_BUS_NAME).unwrap()).await;
        assert_eq!(queued.unwrap().len(), 1);
        assert!(first.release_name(BROKER_BUS_NAME).await.unwrap());
        assert!(!dbus.name_has_owner(name).await.unwrap());
        // Nom libre : la seconde peut le prendre.
        assert!(claim_name(&second).await.unwrap());
    }

    #[test]
    fn activity_tracks_in_flight_calls() {
        let a = Activity::default();
        {
            let _g = a.enter();
            let _h = a.enter();
            assert_eq!(a.in_flight(), 2);
        }
        assert_eq!(a.in_flight(), 0);
        assert!(a.idle_for() < Duration::from_secs(5));
    }
}
