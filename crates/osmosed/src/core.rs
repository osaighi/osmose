//! Cœur de l'agent de session, indépendant du transport D-Bus.
//!
//! Les méthodes reflètent l'interface `org.osmose.Assistant1` ; les signaux passent par un
//! canal d'[`Event`] (émis dans l'ordre par une seule tâche).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use osmose_ai::agent::{ToolExecutor, ToolOutput, run_agent};
use osmose_ai::types::{Block, Effort, Message, Role, TurnEvent, TurnRequest};
use osmose_ai::{AiError, Provider};
use osmose_proto::assistant::{AiSettings, LinkStatus, LoginChallenge, ProposalOrigin, ProviderKind, ToolProposal};
use osmose_proto::broker::ActionResult;
use osmose_proto::profile::Profile;
use osmose_proto::tools::{LocalAction, ToolInvocation, catalog, parse_tool_call};
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;

use crate::broker::{self, BrokerClient};
use crate::config::{self, Config, MAX_CONVERSATIONS, MAX_PROMPT};
use crate::confirm::{Confirmations, TokenCheck, Tokens};
use crate::events::{Event, EventTx};
use crate::history::{Conversations, valid_conversation_id};
use crate::invocation;
use crate::local;
use crate::prompt::{self, DOCTOR_CONVERSATION};
use crate::providers::{ProviderFactory, Providers, parse_kind};

/// Texte renvoyé au modèle quand l'utilisateur refuse une action.
pub const DECLINED: &str = "The user declined this action.";
/// Durée de surveillance d'une connexion par navigateur (attente d'un changement d'état,
/// sans coût).
const LOGIN_WATCH: Duration = Duration::from_secs(20 * 60);
/// Durée de surveillance d'une connexion qui se termine dans un terminal (`claude`, `ant`) :
/// chaque vérification lance un programme.
const TERMINAL_LOGIN_WATCH: Duration = Duration::from_secs(15 * 60);
/// Taille maximale d'une URL de retour ou d'une clé collée.
const MAX_LOGIN_INPUT: usize = 8 * 1024;

/// Erreur renvoyée aux clients D-Bus (message français).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    InvalidArgs(String),
    Failed(String),
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CoreError::InvalidArgs(m) | CoreError::Failed(m) => f.write_str(m),
        }
    }
}

type CoreResult<T> = Result<T, CoreError>;

struct RequestEntry {
    conversation_id: String,
    abort: Option<AbortHandle>,
    /// La requête est servie par un fournisseur à boucle externe (Claude Code).
    external: bool,
}

/// Résultat d'une requête terminée.
struct Finished {
    appended: Vec<Message>,
    final_text: String,
    external_session: Option<Option<String>>,
}

pub struct Core {
    cfg: Config,
    events: EventTx,
    settings: Mutex<SettingsState>,
    /// Dernier statut effectif connu des clients (émis par `link_changed` ou renvoyé par
    /// `LinkStatus`).
    last_link: Mutex<Option<LinkStatus>>,
    profile: Mutex<Profile>,
    /// Sérialise « enregistrer + appliquer » le profil.
    profile_io: tokio::sync::Mutex<()>,
    providers: Providers,
    conversations: Mutex<Conversations>,
    requests: Mutex<HashMap<String, RequestEntry>>,
    confirmations: Confirmations,
    tokens: Tokens,
    broker: Arc<dyn BrokerClient>,
    watchers: Mutex<HashMap<ProviderKind, AbortHandle>>,
    me: Weak<Core>,
}

/// Futur résolu quand le client D-Bus qui a lancé une connexion quitte le bus.
pub type ClientGone = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Délai avant la vérification suivante d'une connexion par terminal (`elapsed` : temps écoulé
/// depuis son début) : fréquente au début, puis espacée, car chaque vérification lance
/// `claude auth status` ou `ant` (au plus ~70 lancements sur toute la fenêtre).
pub fn login_poll_delay(elapsed: Duration) -> Duration {
    if elapsed < Duration::from_secs(90) {
        Duration::from_secs(3)
    } else if elapsed < Duration::from_secs(5 * 60) {
        Duration::from_secs(10)
    } else {
        Duration::from_secs(30)
    }
}

/// Confirmation exigée : règle du catalogue (`osmose_proto`), qui couvre aussi toute note à
/// mémoriser (`set_preferences.remember`) : une note est relue à chaque conversation, une
/// injection indirecte (journal, description de paquet…) ne doit pas pouvoir s'y installer sans
/// que l'utilisateur la voie et l'accepte.
pub fn requires_confirmation(inv: &ToolInvocation) -> bool {
    inv.needs_confirmation()
}

/// Résumé français d'une invocation (la note à mémoriser y figure en entier).
pub fn summary_of(inv: &ToolInvocation) -> String {
    inv.summary_fr()
}

/// Réglages IA en mémoire, relus quand `ai.toml` change sur disque.
struct SettingsState {
    value: AiSettings,
    stamp: Option<config::FileStamp>,
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn not_linked_status() -> LinkStatus {
    LinkStatus {
        linked: false,
        provider: None,
        account_label: None,
        detail: Some(
            "Aucun compte IA n'est lié. Connectez ChatGPT, Claude ou une clé API pour utiliser l'assistant.".into(),
        ),
    }
}

fn assistant_text(text: String) -> Message {
    Message { role: Role::Assistant, blocks: vec![Block::Text { text }] }
}

impl Core {
    pub fn new(cfg: Config, events: EventTx, factory: ProviderFactory, broker: Arc<dyn BrokerClient>) -> Arc<Self> {
        let settings = SettingsState {
            value: config::load_settings(&cfg.settings_file),
            stamp: config::file_stamp(&cfg.settings_file),
        };
        let profile = config::load_profile(&cfg.profile_file);
        Arc::new_cyclic(|me| Core {
            conversations: Mutex::new(Conversations::new(cfg.max_history, MAX_CONVERSATIONS)),
            confirmations: Confirmations::new(cfg.confirm_timeout),
            tokens: Tokens::new(cfg.token_ttl),
            settings: Mutex::new(settings),
            last_link: Mutex::new(None),
            profile: Mutex::new(profile),
            profile_io: tokio::sync::Mutex::new(()),
            providers: Providers::new(factory),
            requests: Mutex::new(HashMap::new()),
            watchers: Mutex::new(HashMap::new()),
            cfg,
            events,
            broker,
            me: me.clone(),
        })
    }

    fn arc(&self) -> Arc<Core> {
        self.me.upgrade().expect("Core vivant")
    }

    fn emit(&self, ev: Event) {
        let _ = self.events.send(ev);
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// Réglages IA courants (relus si `ai.toml` a été modifié à la main ; un fichier devenu
    /// invalide laisse les valeurs en mémoire inchangées). Les fournisseurs déjà construits
    /// gardent les modèles lus à leur construction.
    pub fn settings(&self) -> AiSettings {
        let mut s = self.settings.lock().unwrap();
        self.refresh_settings(&mut s);
        s.value.clone()
    }

    fn refresh_settings(&self, s: &mut SettingsState) {
        let stamp = config::file_stamp(&self.cfg.settings_file);
        if stamp.is_some() && stamp != s.stamp {
            match config::read_settings(&self.cfg.settings_file) {
                Some(v) => s.value = v,
                None => tracing::warn!("réglages IA invalides : valeurs en mémoire conservées"),
            }
            s.stamp = stamp;
        }
    }

    pub fn profile(&self) -> Profile {
        self.profile.lock().unwrap().clone()
    }

    pub fn providers_built(&self) -> usize {
        self.providers.built_count()
    }

    pub fn pending_confirmations(&self) -> usize {
        self.confirmations.pending_count()
    }

    pub fn running_requests(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// Historique d'une conversation (tests, diagnostic).
    pub fn history(&self, conversation_id: &str) -> Vec<Message> {
        self.conversations.lock().unwrap().snapshot(conversation_id).0
    }

    fn provider(&self, kind: ProviderKind) -> Arc<dyn Provider> {
        let settings = self.settings();
        self.providers.get(kind, &settings)
    }

    /// Change le fournisseur actif. Seul `active` est modifié dans `ai.toml` (lecture,
    /// modification, écriture) : les modifications manuelles des autres réglages sont gardées.
    fn set_active(&self, kind: Option<ProviderKind>) {
        let mut s = self.settings.lock().unwrap();
        self.refresh_settings(&mut s);
        if s.value.active == kind {
            return;
        }
        s.value.active = kind;
        match config::update_settings(&self.cfg.settings_file, |f| f.active = kind) {
            Ok(saved) => {
                s.value = saved;
                s.stamp = config::file_stamp(&self.cfg.settings_file);
            }
            Err(e) => tracing::warn!("réglages IA non enregistrés : {e}"),
        }
    }

    // ------------------------------------------------------------ liaison

    /// Statut du fournisseur actif : `settings.active`, sinon le premier fournisseur lié
    /// (qui devient alors actif). Si ce statut effectif diffère du dernier connu des clients
    /// (identifiants importés par `osm login chatgpt --import`, connexion terminée dans un
    /// terminal…), `link_changed` est émis.
    pub async fn link_status(&self) -> LinkStatus {
        let st = self.effective_status().await;
        self.observe_link(&st);
        st
    }

    async fn effective_status(&self) -> LinkStatus {
        let active = self.settings().active;
        if let Some(k) = active {
            return self.provider(k).status().await;
        }
        for k in ProviderKind::ALL {
            let st = self.provider(k).status().await;
            if st.linked {
                self.set_active(Some(k));
                return st;
            }
        }
        not_linked_status()
    }

    async fn active_provider(&self) -> Result<Arc<dyn Provider>, String> {
        let active = self.settings().active;
        if let Some(k) = active {
            return Ok(self.provider(k));
        }
        let st = self.link_status().await;
        match st.provider.filter(|_| st.linked) {
            Some(k) => Ok(self.provider(k)),
            None => Err(AiError::NotLinked.to_string()),
        }
    }

    /// Une connexion vient d'aboutir : le fournisseur devient actif s'il n'y en a pas
    /// d'autre de lié (le compte effectif ne change jamais en silence), puis `link_changed`
    /// est émis.
    async fn on_linked(&self, kind: ProviderKind) {
        let active = self.settings().active;
        let keep = match active {
            Some(a) if a == kind => None,
            Some(a) => self.provider(a).status().await.linked.then_some(a),
            // Aucun choix enregistré : le compte effectif est le premier lié ; il le reste.
            None => self.first_linked_except(kind).await,
        };
        self.set_active(Some(keep.unwrap_or(kind)));
        let st = self.effective_status().await;
        self.emit_link(&st);
    }

    async fn first_linked_except(&self, kind: ProviderKind) -> Option<ProviderKind> {
        for k in ProviderKind::ALL {
            if k != kind && self.provider(k).status().await.linked {
                return Some(k);
            }
        }
        None
    }

    /// Émet `link_changed` avec le statut **effectif** (jamais celui d'un autre fournisseur).
    fn emit_link(&self, st: &LinkStatus) {
        *self.last_link.lock().unwrap() = Some(st.clone());
        if let Ok(json) = serde_json::to_string(st) {
            self.emit(Event::LinkChanged { status_json: json });
        }
    }

    /// Note le statut effectif qui vient d'être calculé ; émet `link_changed` s'il diffère du
    /// dernier statut connu des clients. Le tout premier calcul sert de référence.
    fn observe_link(&self, st: &LinkStatus) {
        let changed = {
            let mut last = self.last_link.lock().unwrap();
            match last.as_ref() {
                Some(prev) => prev != st,
                None => {
                    *last = Some(st.clone());
                    false
                }
            }
        };
        if changed {
            self.emit_link(st);
        }
    }

    fn stop_watcher(&self, kind: ProviderKind) {
        if let Some(h) = self.watchers.lock().unwrap().remove(&kind) {
            h.abort();
        }
    }

    /// Retire la surveillance de `kind` si c'est bien la tâche courante (une nouvelle
    /// connexion a pu la remplacer entre-temps).
    fn forget_watcher(&self, kind: ProviderKind) {
        let mut w = self.watchers.lock().unwrap();
        if tokio::task::try_id().is_some_and(|id| w.get(&kind).is_some_and(|h| h.id() == id)) {
            w.remove(&kind);
        }
    }

    /// Surveille une connexion en cours (retour du navigateur, ou terminal pour les flux
    /// externes, vérifiés à intervalles croissants) et émet `link_changed` quand le statut
    /// effectif change. Une connexion par terminal n'est plus vérifiée quand le client qui
    /// l'a lancée a quitté le bus (`client_gone`).
    fn watch_login(
        &self,
        kind: ProviderKind,
        provider: Arc<dyn Provider>,
        mut rx: watch::Receiver<LinkStatus>,
        poll: bool,
        client_gone: Option<ClientGone>,
    ) {
        self.stop_watcher(kind);
        let core = self.arc();
        let task = tokio::spawn(async move {
            rx.borrow_and_update();
            let start = tokio::time::Instant::now();
            let deadline = start + if poll { TERMINAL_LOGIN_WATCH } else { LOGIN_WATCH };
            let mut next_poll = start + login_poll_delay(Duration::ZERO);
            let mut gone: ClientGone = match client_gone {
                Some(f) if poll => f,
                _ => Box::pin(std::future::pending()),
            };
            let mut watching = true;
            loop {
                let st = tokio::select! {
                    r = rx.changed(), if watching => match r {
                        Ok(()) => rx.borrow_and_update().clone(),
                        Err(_) => {
                            watching = false;
                            if !poll { break; }
                            continue;
                        }
                    },
                    _ = tokio::time::sleep_until(next_poll), if poll => {
                        let st = provider.status().await;
                        let now = tokio::time::Instant::now();
                        next_poll = now + login_poll_delay(now - start);
                        st
                    }
                    _ = &mut gone => break,
                    _ = tokio::time::sleep_until(deadline) => break,
                };
                if st.linked {
                    core.forget_watcher(kind);
                    core.on_linked(kind).await;
                    return;
                }
                // Un fournisseur qui n'est pas le compte actif ne change pas le statut effectif.
                if core.settings().active == Some(kind) {
                    core.observe_link(&st);
                }
            }
            core.forget_watcher(kind);
        });
        self.watchers.lock().unwrap().insert(kind, task.abort_handle());
    }

    pub async fn start_login(&self, provider: &str) -> CoreResult<LoginChallenge> {
        self.start_login_for(provider, None).await
    }

    /// `StartLogin` ; `client_gone` se résout quand le client appelant quitte le bus.
    pub async fn start_login_for(&self, provider: &str, client_gone: Option<ClientGone>) -> CoreResult<LoginChallenge> {
        let kind = parse_kind(provider).map_err(CoreError::InvalidArgs)?;
        let p = self.provider(kind);
        let rx = p.status_watch();
        let challenge = p.start_login().await.map_err(|e| CoreError::Failed(e.to_string()))?;
        let poll = challenge.terminal_command.is_some();
        // Fournisseurs à clé : la connexion se termine par CompleteLogin, rien à surveiller.
        if poll || challenge.callback_port.is_some() || challenge.accepts_callback_paste {
            self.watch_login(kind, p, rx, poll, client_gone);
        }
        Ok(challenge)
    }

    pub async fn complete_login(&self, provider: &str, input: &str) -> CoreResult<LinkStatus> {
        let kind = parse_kind(provider).map_err(CoreError::InvalidArgs)?;
        if input.trim().is_empty() || input.len() > MAX_LOGIN_INPUT {
            return Err(CoreError::InvalidArgs("Entrée de connexion vide ou trop longue.".into()));
        }
        let st = self.provider(kind).complete_login(input).await.map_err(|e| CoreError::Failed(e.to_string()))?;
        if st.linked {
            self.stop_watcher(kind);
            self.on_linked(kind).await;
        }
        Ok(st)
    }

    pub async fn logout(&self, provider: &str) -> CoreResult<LinkStatus> {
        let kind = parse_kind(provider).map_err(CoreError::InvalidArgs)?;
        self.stop_watcher(kind);
        let st = self.provider(kind).logout().await.map_err(|e| CoreError::Failed(e.to_string()))?;
        if self.settings().active == Some(kind) {
            self.set_active(None);
        }
        let effective = self.effective_status().await;
        self.emit_link(&effective);
        Ok(st)
    }

    pub async fn set_active_provider(&self, provider: &str) -> CoreResult<LinkStatus> {
        let kind = parse_kind(provider).map_err(CoreError::InvalidArgs)?;
        let st = self.provider(kind).status().await;
        if !st.linked {
            let detail = st.detail.clone().unwrap_or_default();
            return Err(CoreError::Failed(
                format!("« {} » n'est pas connecté. {detail}", kind.label_fr()).trim_end().into(),
            ));
        }
        self.set_active(Some(kind));
        self.emit_link(&st);
        Ok(st)
    }

    // ------------------------------------------------------------ requêtes

    pub fn ask(&self, conversation_id: &str, prompt: &str, client: &str) -> CoreResult<String> {
        if !valid_conversation_id(conversation_id) {
            return Err(CoreError::InvalidArgs("Identifiant de conversation invalide.".into()));
        }
        if prompt.trim().is_empty() {
            return Err(CoreError::InvalidArgs("Demande vide.".into()));
        }
        if prompt.len() > MAX_PROMPT {
            return Err(CoreError::InvalidArgs("Demande trop longue.".into()));
        }
        let origin = match client {
            "shell" => ProposalOrigin::Shell,
            "cli" => ProposalOrigin::Cli,
            _ => return Err(CoreError::InvalidArgs("Client inconnu (shell ou cli).".into())),
        };
        let request_id = new_id();
        {
            let mut reqs = self.requests.lock().unwrap();
            if reqs.values().any(|r| r.conversation_id == conversation_id) {
                return Err(CoreError::Failed("Une demande est déjà en cours dans cette conversation.".into()));
            }
            reqs.insert(
                request_id.clone(),
                RequestEntry { conversation_id: conversation_id.to_string(), abort: None, external: false },
            );
        }
        let core = self.arc();
        let (rid, conv, text) = (request_id.clone(), conversation_id.to_string(), prompt.to_string());
        let task = tokio::spawn(async move { core.run_request(rid, conv, text, origin).await });
        let mut reqs = self.requests.lock().unwrap();
        match reqs.get_mut(&request_id) {
            Some(e) => e.abort = Some(task.abort_handle()),
            None => task.abort(), // annulée entre-temps
        }
        Ok(request_id)
    }

    async fn run_request(self: Arc<Self>, request_id: String, conv: String, prompt: String, origin: ProposalOrigin) {
        let outcome = self.process(&request_id, &conv, &prompt, origin).await;
        // Celui qui retire l'entrée (fin ou annulation) émet le signal final, une seule fois.
        if self.requests.lock().unwrap().remove(&request_id).is_none() {
            return;
        }
        match outcome {
            Ok(f) => {
                self.conversations.lock().unwrap().append(&conv, f.appended, f.external_session);
                self.emit(Event::Done { request_id, final_text: f.final_text });
            }
            Err(message) => self.emit(Event::Failed { request_id, message }),
        }
    }

    async fn process(
        &self,
        request_id: &str,
        conv: &str,
        prompt: &str,
        origin: ProposalOrigin,
    ) -> Result<Finished, String> {
        let provider = self.active_provider().await?;
        let profile = self.profile();
        let settings = self.settings();
        let (history, session) = self.conversations.lock().unwrap().snapshot(conv);
        let external = provider.external_agent();
        if external && let Some(e) = self.requests.lock().unwrap().get_mut(request_id) {
            e.external = true;
        }

        let (tx, mut rx) = mpsc::unbounded_channel::<TurnEvent>();
        let events = self.events.clone();
        let rid = request_id.to_string();
        let forward = async move {
            while let Some(ev) = rx.recv().await {
                let ev = match ev {
                    TurnEvent::TextDelta(text) => Event::Delta { request_id: rid.clone(), text },
                    // Boucle interne : l'exécuteur décrit déjà chaque action.
                    TurnEvent::ToolCallStarted(_) if !external => continue,
                    TurnEvent::ToolCallStarted(name) => {
                        let short = name.strip_prefix(osmose_ai::claude_code::TOOL_PREFIX).unwrap_or(&name);
                        Event::ToolActivity { request_id: rid.clone(), summary: format!("Outil « {short} »") }
                    }
                    TurnEvent::Notice(n) => Event::ToolActivity { request_id: rid.clone(), summary: n },
                };
                let _ = events.send(ev);
            }
        };

        if external {
            let instructions = prompt::external_instructions(&profile, conv);
            let resume = session.clone();
            let run = async move {
                let r = provider.run_external(prompt, &instructions, resume.as_deref(), &tx).await;
                drop(tx);
                r
            };
            let (r, ()) = tokio::join!(run, forward);
            let (text, new_session) = r.map_err(|e| e.to_string())?;
            let new_session = new_session.or(session);
            return Ok(Finished {
                appended: vec![Message::user_text(prompt), assistant_text(text.clone())],
                final_text: text,
                external_session: Some(new_session),
            });
        }

        let effort_name = if conv == DOCTOR_CONVERSATION { &settings.background_effort } else { &settings.effort };
        let mut messages = history;
        messages.push(Message::user_text(prompt));
        let req = TurnRequest {
            instructions: prompt::instructions(&profile, conv),
            messages,
            tools: catalog(),
            effort: Effort::parse(effort_name),
        };
        let executor = AgentExecutor { core: self.arc(), request_id: request_id.to_string(), origin };
        let run = async move {
            let r = run_agent(&*provider, req, &executor, &tx).await;
            drop(tx);
            r
        };
        let (r, ()) = tokio::join!(run, forward);
        let run = r.map_err(|e| e.to_string())?;
        let mut appended = vec![Message::user_text(prompt)];
        appended.extend(run.appended);
        Ok(Finished { appended, final_text: run.final_text, external_session: None })
    }

    pub fn confirm(&self, request_id: &str, proposal_id: &str, approved: bool, sender: Option<&str>) -> CoreResult<()> {
        self.confirmations
            .answer(request_id, proposal_id, approved, sender)
            .map_err(|e| CoreError::Failed(e.message_fr().into()))
    }

    pub fn cancel(&self, request_id: &str) {
        let entry = self.requests.lock().unwrap().remove(request_id);
        if let Some(e) = entry {
            if let Some(a) = e.abort {
                a.abort();
            }
            self.confirmations.reject_request(request_id);
            self.emit(Event::Failed { request_id: request_id.to_string(), message: "Demande annulée.".into() });
        }
    }

    pub fn reset_conversation(&self, conversation_id: &str) -> CoreResult<()> {
        if !valid_conversation_id(conversation_id) {
            return Err(CoreError::InvalidArgs("Identifiant de conversation invalide.".into()));
        }
        let running: Vec<String> = self
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, r)| r.conversation_id == conversation_id)
            .map(|(k, _)| k.clone())
            .collect();
        for id in running {
            self.cancel(&id);
        }
        self.conversations.lock().unwrap().reset(conversation_id);
        Ok(())
    }

    /// Requête unique servie par un fournisseur à boucle externe : les demandes
    /// d'osmose-mcp lui sont rattachées (le client qui a posé la question les voit).
    fn single_external_request(&self) -> Option<String> {
        let reqs = self.requests.lock().unwrap();
        let mut it = reqs.iter().filter(|(_, r)| r.external);
        match (it.next(), it.next()) {
            (Some((id, _)), None) => Some(id.clone()),
            _ => None,
        }
    }

    // ------------------------------------------------------------ outils

    /// Exécute une invocation validée. Les données `user_only` sont émises par le signal
    /// `user_only` puis **retirées** du résultat renvoyé.
    pub async fn execute_invocation(&self, inv: &ToolInvocation, request_id: &str) -> ActionResult {
        let summary = summary_of(inv);
        self.emit(Event::ToolActivity { request_id: request_id.into(), summary: format!("En cours : {summary}") });
        let mut r = match inv {
            ToolInvocation::Broker(a) => broker::execute(&*self.broker, a).await,
            ToolInvocation::Local(l) => self.execute_local(l).await,
        };
        let status = if r.ok { "Terminé" } else { "Échec" };
        self.emit(Event::ToolActivity { request_id: request_id.into(), summary: format!("{status} : {summary}") });
        if let Some(private) = r.user_only.take() {
            self.emit(Event::UserOnly { request_id: request_id.into(), payload_json: private.to_string() });
        }
        r
    }

    async fn execute_local(&self, action: &LocalAction) -> ActionResult {
        let lang = self.profile.lock().unwrap().language.clone();
        match action {
            LocalAction::SystemInfo => local::system_info::action(),
            LocalAction::ListInstalledApps { filter } => local::apps::list_action(&self.cfg, filter.as_deref(), &lang),
            LocalAction::SearchPackages { query } => local::packages::search(&self.cfg, query).await,
            LocalAction::RunWindowsApp { path } => local::wine::run(&self.cfg, path).await,
            LocalAction::WineFixApply { app_id, fix } => local::wine::fix(&self.cfg, app_id, fix).await,
            LocalAction::LaunchApp { desktop_id } => local::apps::launch(&self.cfg, desktop_id, &lang).await,
            LocalAction::SetPreferences { theme, font_scale, favorites, remember } => {
                self.set_preferences(*theme, *font_scale, favorites.clone(), remember.clone()).await
            }
        }
    }

    /// `RequestConfirmation` : renvoie un jeton (`""` si refusé ou délai dépassé).
    pub async fn request_confirmation(
        &self,
        tool: &str,
        invocation_json: &str,
        sender: Option<&str>,
    ) -> CoreResult<String> {
        let (inv, name) = invocation::parse_external(invocation_json).map_err(CoreError::InvalidArgs)?;
        if tool != name {
            return Err(CoreError::InvalidArgs("Le nom de l'outil ne correspond pas à l'invocation.".into()));
        }
        if !inv.needs_confirmation() {
            return Err(CoreError::InvalidArgs("Cette action ne demande pas de confirmation.".into()));
        }
        let request_id = self.single_external_request().unwrap_or_else(|| format!("external-{}", new_id()));
        let proposal = ToolProposal {
            request_id: request_id.clone(),
            proposal_id: new_id(),
            origin: ProposalOrigin::External,
            tool: name.to_string(),
            invocation: serde_json::to_value(&inv).unwrap_or_default(),
            summary_fr: summary_of(&inv),
        };
        let approved = self.confirmations.propose(&self.events, proposal, sender.map(str::to_string)).await;
        Ok(if approved { self.tokens.issue(invocation::digest(&inv), &request_id) } else { String::new() })
    }

    /// `ExecuteTool` : JSON d'`ActionResult` sans `user_only`.
    pub async fn execute_tool(&self, invocation_json: &str, token: &str) -> CoreResult<String> {
        self.execute_tool_from(invocation_json, token, None).await
    }

    /// `ExecuteTool` appelé par `sender` (nom unique D-Bus). Toute invocation qui exige une
    /// confirmation (y compris une note à mémoriser) doit présenter un jeton de
    /// `RequestConfirmation` lié à cette invocation exacte.
    pub async fn execute_tool_from(
        &self,
        invocation_json: &str,
        token: &str,
        _sender: Option<&str>,
    ) -> CoreResult<String> {
        let (inv, _name) = invocation::parse_external(invocation_json).map_err(CoreError::InvalidArgs)?;
        let request_id = if inv.needs_confirmation() {
            match self.tokens.consume(token, &invocation::digest(&inv)) {
                TokenCheck::Valid(rid) => rid,
                TokenCheck::Expired => {
                    return result_json(&ActionResult::err("Confirmation expirée : l'action n'a pas été exécutée."));
                }
                TokenCheck::Unknown | TokenCheck::Mismatch => {
                    return result_json(&ActionResult::err(
                        "Confirmation absente ou invalide pour cette action : elle n'a pas été exécutée.",
                    ));
                }
            }
        } else {
            self.single_external_request().unwrap_or_else(|| format!("external-{}", new_id()))
        };
        let r = self.execute_invocation(&inv, &request_id).await;
        result_json(&r)
    }

    // ------------------------------------------------------------ profil

    async fn set_preferences(
        &self,
        theme: Option<osmose_proto::profile::Theme>,
        font_scale: Option<f32>,
        favorites: Option<Vec<String>>,
        remember: Option<String>,
    ) -> ActionResult {
        if let Some(bad) = favorites.iter().flatten().find(|f| !config::valid_favorite(f)) {
            return ActionResult::err(format!("Identifiant d'application invalide : « {bad} »."));
        }
        if remember.as_deref().is_some_and(|r| r.chars().any(char::is_control)) {
            return ActionResult::err("« remember » ne doit pas contenir de caractère de contrôle.");
        }
        let _io = self.profile_io.lock().await;
        let mut p = self.profile();
        p.apply_preferences(theme, font_scale, favorites, remember);
        if let Err(e) = config::save_profile(&self.cfg.profile_file, &p) {
            return ActionResult::err(format!("Impossible d'enregistrer vos préférences : {e}"));
        }
        *self.profile.lock().unwrap() = p.clone();
        let message = match apply_desktop(&self.cfg, &p).await {
            Ok(()) => "Préférences enregistrées et appliquées au bureau.".to_string(),
            Err(e) => format!("Préférences enregistrées, mais le bureau n'a pas pu être mis à jour : {e}"),
        };
        let mut r = ActionResult::ok(message);
        r.data = Some(serde_json::json!({
            "theme": invocation::theme_str(p.theme),
            "font_scale": p.font_scale,
            "favorites": p.favorites,
            "remembered_facts": p.notes.len(),
        }));
        r
    }

    pub fn get_profile(&self) -> CoreResult<String> {
        serde_json::to_string(&self.profile()).map_err(|e| CoreError::Failed(e.to_string()))
    }

    pub async fn set_profile(&self, profile_json: &str) -> CoreResult<()> {
        if profile_json.len() > 64 * 1024 {
            return Err(CoreError::InvalidArgs("Profil trop volumineux.".into()));
        }
        let p: Profile =
            serde_json::from_str(profile_json).map_err(|e| CoreError::InvalidArgs(format!("Profil invalide : {e}")))?;
        config::validate_profile(&p).map_err(CoreError::InvalidArgs)?;
        let _io = self.profile_io.lock().await;
        config::save_profile(&self.cfg.profile_file, &p)
            .map_err(|e| CoreError::Failed(format!("Impossible d'enregistrer le profil : {e}")))?;
        *self.profile.lock().unwrap() = p.clone();
        if let Err(e) = apply_desktop(&self.cfg, &p).await {
            tracing::warn!("préférences du bureau non appliquées : {e}");
        }
        Ok(())
    }
}

fn result_json(r: &ActionResult) -> CoreResult<String> {
    serde_json::to_string(r).map_err(|e| CoreError::Failed(e.to_string()))
}

/// Arguments d'`apply-desktop` pour un profil.
pub fn apply_desktop_args(p: &Profile) -> Vec<String> {
    let favorites: Vec<&str> = p.favorites.iter().map(String::as_str).filter(|f| config::valid_favorite(f)).collect();
    vec![
        "--theme".into(),
        invocation::theme_str(p.theme).into(),
        "--font-scale".into(),
        format!("{:.2}", p.font_scale.clamp(0.75, 2.0)),
        "--favorites".into(),
        favorites.join(","),
    ]
}

/// Applique le profil au bureau (`/usr/libexec/osmose/apply-desktop`).
pub async fn apply_desktop(cfg: &Config, p: &Profile) -> Result<(), String> {
    if !cfg.apply_desktop.is_file() {
        return Err("outil apply-desktop absent".into());
    }
    let args: Vec<std::ffi::OsString> = apply_desktop_args(p).into_iter().map(Into::into).collect();
    match local::cmd::run(&cfg.apply_desktop, &args, Duration::from_secs(30), 16 * 1024).await {
        Ok(o) if o.success => Ok(()),
        Ok(o) => Err(format!("apply-desktop a échoué (code {})", o.code.unwrap_or(-1))),
        Err(e) => Err(format!("apply-desktop : {e}")),
    }
}

/// Exécuteur d'outils d'une requête (boucle interne).
struct AgentExecutor {
    core: Arc<Core>,
    request_id: String,
    origin: ProposalOrigin,
}

#[async_trait]
impl ToolExecutor for AgentExecutor {
    async fn call(&self, _call_id: &str, name: &str, arguments: &serde_json::Value) -> ToolOutput {
        let inv = match parse_tool_call(name, arguments) {
            Ok(i) => i,
            Err(e) => return ToolOutput { content: e.0, is_error: true },
        };
        if requires_confirmation(&inv) {
            let proposal = ToolProposal {
                request_id: self.request_id.clone(),
                proposal_id: new_id(),
                origin: self.origin,
                tool: name.to_string(),
                invocation: serde_json::to_value(&inv).unwrap_or_default(),
                summary_fr: summary_of(&inv),
            };
            if !self.core.confirmations.propose(&self.core.events, proposal, None).await {
                return ToolOutput { content: DECLINED.into(), is_error: false };
            }
        }
        let r = self.core.execute_invocation(&inv, &self.request_id).await;
        ToolOutput { content: r.for_model().to_string(), is_error: !r.ok }
    }
}
