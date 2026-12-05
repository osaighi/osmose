//! Côté Slint : fenêtres créées à la demande (et libérées à la fermeture pour économiser
//! la mémoire), état central [`App`] dans le fil de l'interface.
//!
//! Tout passe par [`dispatch`] (fil de l'interface) ou [`post`] (autres fils) : les rappels
//! Slint ne touchent jamais l'état directement, ce qui évite les emprunts imbriqués.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use osmose_proto::assistant::{LoginChallenge, ProposalOrigin, ProviderKind, ToolProposal};
use osmose_proto::profile::{Profile, Theme as ThemeKind};
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, PhysicalPosition, PhysicalSize, Rgba8Pixel,
    SharedPixelBuffer, SharedString, VecModel,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::backend::Cmd;
use crate::model::{
    AccountMode, AgentEvent, CHATGPT_USAGE_URL, CardState, Conv, Effect, Entry, EntryKind, GateStep, Hub, IntroChange,
    LoginMode, ONBOARDING_GREETING, PlanIntro, PlanStrip, Secret, account_line, account_mode_line, billing_fr,
    login_mode, providers_in_order, short_name_fr, ssh_tip,
};
use crate::{
    AssistantWindow, ChatEntry, ConfirmWindow, GateWindow, NotifyWindow, PlanIntroWindow, ProviderItem, SecretWindow,
    Theme, UsageWindow,
};

/// Hauteur réservée au panneau du bas (lxpanel).
pub const PANEL_HEIGHT: i32 = 34;
/// Marge entre les fenêtres flottantes et le bord de l'écran.
pub const MARGIN: i32 = 12;
/// Durée d'affichage d'une notification.
pub const NOTIFY_DURATION: Duration = Duration::from_secs(8);
/// Notifications en attente au maximum.
pub const MAX_PENDING_NOTIFICATIONS: usize = 8;
/// Délai avant que « Autoriser » soit cliquable dans un dialogue (évite un clic réflexe).
pub const ARM_DELAY: Duration = Duration::from_millis(1200);
/// Taille maximale d'une URL de retour ou d'une clé collée.
pub const MAX_LOGIN_INPUT: usize = 8192;

/// Message traité par l'interface.
pub enum Msg {
    // Service org.osmose.Shell1
    ToggleAssistant,
    ShowGate,
    Notify {
        title: String,
        body: String,
    },
    // Agent
    Agent(AgentEvent),
    Profile(Profile),
    Unreachable(String),
    AgentLost,
    AskStarted {
        conv: Conv,
        request_id: String,
    },
    AskFailed {
        conv: Conv,
        msg: String,
    },
    ConfirmFailed {
        conv: Option<Conv>,
        proposal_id: String,
        msg: String,
    },
    /// Défi de la tentative de connexion `seq`.
    Challenge {
        seq: u64,
        challenge: LoginChallenge,
    },
    /// Échec d'une tentative de connexion (`Some(seq)`) ou d'une autre opération de la porte.
    LoginError(Option<u64>, String),
    Onboarded(Profile),
    // Fenêtres
    Send(Conv, String),
    CardAnswer(Conv, String, bool),
    Stop(Conv),
    NewConversation,
    CloseAssistant,
    Choose(String),
    GateBack,
    CompleteLogin(String),
    OpenTerminal,
    CheckStatus,
    GoOnboarding,
    Finish,
    CloseGate,
    Logout,
    LogoutFailed(String),
    Retry,
    DialogAnswer(bool),
    DialogArm(String),
    NotifyDismissed,
    NotifyExpired(u64),
    SecretSave,
    SecretClose,
    /// « Gérer l'utilisation » (forfait ChatGPT).
    ManageUsage,
    UsageClose,
    /// « Compris » dans « Vous utilisez votre forfait ChatGPT ».
    IntroDismiss,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static QUEUE: RefCell<VecDeque<Msg>> = const { RefCell::new(VecDeque::new()) };
}

/// Installe l'état de l'interface (fil Slint).
pub fn install(cmd: UnboundedSender<Cmd>) {
    APP.with(|a| *a.borrow_mut() = Some(App::new(cmd)));
}

/// Traite un message dans le fil de l'interface.
pub fn dispatch(msg: Msg) {
    QUEUE.with(|q| q.borrow_mut().push_back(msg));
    APP.with(|cell| {
        // Déjà en cours de traitement plus haut dans la pile : le message y sera lu.
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(app) = guard.as_mut() else { return };
        while let Some(m) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
            app.handle(m);
        }
    });
}

/// Transmet un message depuis un autre fil.
pub fn post(msg: Msg) {
    if slint::invoke_from_event_loop(move || dispatch(msg)).is_err() {
        // Boucle d'événements arrêtée : rien à afficher.
    }
}

thread_local! {
    /// Vrai pendant la création d'une fenêtre « passive » (notification) : lu une seule
    /// fois par [`window_attributes_hook`].
    static NEXT_WINDOW_PASSIVE: Cell<bool> = const { Cell::new(false) };
}

/// Crée une fenêtre qui ne doit jamais prendre le focus clavier.
fn create_passive<T>(new: impl FnOnce() -> Result<T, slint::PlatformError>) -> Result<T, slint::PlatformError> {
    NEXT_WINDOW_PASSIVE.with(|p| p.set(true));
    let w = new();
    NEXT_WINDOW_PASSIVE.with(|p| p.set(false));
    w
}

/// Consomme l'indication « fenêtre passive » (une seule fenêtre par appel à
/// [`create_passive`]).
fn take_passive() -> bool {
    NEXT_WINDOW_PASSIVE.with(|p| p.replace(false))
}

/// Attributs winit des fenêtres créées par l'interface (installé dans `main`).
///
/// Une notification ne doit jamais voler le focus : sinon Échap (refus d'un dialogue de
/// confirmation affiché au même moment) ou la saisie dans l'assistant partiraient vers
/// elle. Sous X11, seule une fenêtre « override-redirect » (non gérée par le gestionnaire
/// de fenêtres, comme celles des démons de notification) en donne la garantie : winit 0.30
/// n'applique pas `with_active(false)` sous X11. Le type `_NET_WM_WINDOW_TYPE_NOTIFICATION`
/// renseigne les compositeurs.
pub fn window_attributes_hook(attrs: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    use winit::platform::x11::{WindowAttributesExtX11, WindowType};
    if take_passive() {
        attrs.with_override_redirect(true).with_x11_window_type(vec![WindowType::Notification])
    } else {
        attrs
    }
}

/// Affiche une fenêtre si elle ne l'est pas déjà.
///
/// Slint 1.19 (backend winit) : le premier `show()` sur une fenêtre déjà affichée la fait
/// repasser par le chemin d'apparition (`ShownFirstTime` → `Shown`), qui annule la demande
/// de rafraîchissement en attente sans redessiner. Si l'état venait de changer (clic sur une
/// carte de la porte d'accès, déplacement et clic dans le même lot d'événements X, comme les
/// envoient les clients RDP), le suivi de rafraîchissement restait « sale » sans image à
/// venir : la fenêtre ne se redessinait plus jamais (ni survol, ni changement d'écran).
fn show_window<T: ComponentHandle>(w: &T) {
    if !w.window().is_visible() {
        let _ = w.show();
    }
}

/// Libère une fenêtre après le traitement de l'événement en cours.
fn release<T: ComponentHandle + 'static>(w: T) {
    let _ = w.hide();
    slint::Timer::single_shot(Duration::ZERO, move || drop(w));
}

/// Taille de l'écran X11 (en pixels physiques).
fn screen_size() -> Option<(i32, i32)> {
    let (conn, n) = x11rb::connect(None).ok()?;
    let s = x11rb::connection::Connection::setup(&conn).roots.get(n)?;
    Some((i32::from(s.width_in_pixels), i32::from(s.height_in_pixels)))
}

fn to_chat(e: &Entry) -> ChatEntry {
    ChatEntry {
        kind: match e.kind {
            EntryKind::User => 0,
            EntryKind::Assistant => 1,
            EntryKind::Activity => 2,
            EntryKind::Proposal => 3,
            EntryKind::Error => 4,
            EntryKind::Notice => 5,
            EntryKind::UsageLimit => 6,
        },
        text: e.text.as_str().into(),
        proposal_id: e.proposal_id.as_str().into(),
        state: match e.state {
            CardState::None => 0,
            CardState::Pending => 1,
            CardState::Approved => 2,
            CardState::Refused => 3,
            CardState::Expired => 4,
        },
    }
}

/// Met à jour un modèle Slint ligne par ligne (évite de tout redessiner pendant le flux).
fn update_model(model: &VecModel<ChatEntry>, entries: &[Entry]) {
    while model.row_count() > entries.len() {
        model.remove(model.row_count() - 1);
    }
    for (i, e) in entries.iter().enumerate() {
        let row = to_chat(e);
        if i < model.row_count() {
            if model.row_data(i).as_ref() != Some(&row) {
                model.set_row_data(i, row);
            }
        } else {
            model.push(row);
        }
    }
}

fn qr_image(data: &str, target_px: usize) -> Option<slint::Image> {
    let img = crate::qr::render(data, crate::qr::scale_for(data, target_px))?;
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&img.pixels, img.width, img.height);
    Some(slint::Image::from_rgba8(buf))
}

macro_rules! apply_theme {
    ($win:expr, $dark:expr, $scale:expr) => {{
        let t = $win.global::<Theme>();
        t.set_dark($dark);
        t.set_scale($scale);
    }};
}

struct AssistantUi {
    win: AssistantWindow,
    model: Rc<VecModel<ChatEntry>>,
}

struct GateUi {
    win: GateWindow,
    chat: Rc<VecModel<ChatEntry>>,
    qr_for: String,
}

struct DialogUi {
    win: ConfirmWindow,
    proposal_id: String,
}

struct NotifyUi {
    win: NotifyWindow,
    serial: u64,
}

struct SecretUi {
    win: SecretWindow,
    secret: Secret,
}

struct UsageUi {
    win: UsageWindow,
}

struct IntroUi {
    win: PlanIntroWindow,
}

struct App {
    hub: Hub,
    cmd: UnboundedSender<Cmd>,
    dark: bool,
    scale: f32,
    assistant: Option<AssistantUi>,
    gate: Option<GateUi>,
    dialog: Option<DialogUi>,
    notify: Option<NotifyUi>,
    notifications: VecDeque<(String, String)>,
    notify_serial: u64,
    secret: Option<SecretUi>,
    usage: Option<UsageUi>,
    intro: Option<IntroUi>,
    /// Indicateur « Vous utilisez votre forfait ChatGPT » déjà vu (`~/.local/state/osmose`).
    intro_file: PathBuf,
    /// Défi pour lequel le terminal a déjà été ouvert automatiquement.
    terminal_opened: Option<Vec<String>>,
}

impl App {
    fn new(cmd: UnboundedSender<Cmd>) -> Self {
        let intro_file = crate::session::plan_intro_file();
        let mut hub = Hub::default();
        hub.plan_intro = PlanIntro::new(crate::session::plan_intro_seen(&intro_file));
        Self {
            hub,
            cmd,
            dark: false,
            scale: 1.0,
            assistant: None,
            gate: None,
            dialog: None,
            notify: None,
            notifications: VecDeque::new(),
            notify_serial: 0,
            secret: None,
            usage: None,
            intro: None,
            intro_file,
            terminal_opened: None,
        }
    }

    fn send_cmd(&self, c: Cmd) {
        let _ = self.cmd.send(c);
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::ToggleAssistant => self.toggle_assistant(),
            Msg::ShowGate => {
                self.hub.gate.force_show();
                self.send_cmd(Cmd::Refresh);
                self.sync_gate();
            }
            Msg::Notify { title, body } => self.push_notification(title, body),
            Msg::Agent(ev) => {
                let fx = self.hub.on_event(ev);
                self.apply(fx);
            }
            Msg::Profile(p) => {
                self.set_theme(&p);
                self.hub.gate.on_profile(p);
                self.sync_gate();
            }
            Msg::Unreachable(m) => {
                let was_reachable = self.hub.gate.agent_reachable;
                self.hub.gate.on_agent_unreachable(m.clone());
                self.sync_gate();
                if was_reachable && !self.hub.gate.visible() {
                    self.push_notification("Assistant Osmose".into(), m);
                }
                self.refresh_conv(Conv::Assistant);
            }
            Msg::AgentLost => {
                let fx = self.hub.agent_lost("L'agent Osmose s'est arrêté ; la demande a été interrompue.");
                self.apply(fx);
            }
            Msg::AskStarted { conv, request_id } => {
                let fx = self.hub.started(conv, &request_id);
                self.apply(fx);
            }
            Msg::AskFailed { conv, msg } => {
                let fx = self.hub.start_failed(conv, &msg);
                self.apply(fx);
            }
            Msg::ConfirmFailed { conv, proposal_id, msg } => match conv {
                Some(c) => {
                    let conv = self.hub.conversation_mut(c);
                    conv.expire(&proposal_id);
                    conv.notice(&format!("Réponse non transmise : {msg}"));
                    self.refresh_conv(c);
                }
                None => self.push_notification("Réponse non transmise".into(), msg),
            },
            Msg::Challenge { seq, challenge } => {
                // Défi d'une tentative abandonnée ou d'un autre fournisseur : ignoré (ni écran,
                // ni terminal).
                if !self.hub.gate.on_challenge(seq, challenge) {
                    return;
                }
                let auto_terminal = match (self.hub.gate.login_provider(), self.hub.gate.step_challenge()) {
                    (Some(p), Some(c)) if login_mode(p, Some(c)) == LoginMode::Terminal => c.terminal_command.clone(),
                    _ => None,
                };
                if let Some(cmd) = auto_terminal.filter(|c| !c.is_empty())
                    && self.terminal_opened.as_ref() != Some(&cmd)
                {
                    if let Err(e) = crate::session::open_terminal(&cmd) {
                        self.hub.gate.on_login_error(e);
                    }
                    self.terminal_opened = Some(cmd);
                }
                self.sync_gate();
            }
            Msg::LoginError(seq, m) => {
                let shown = match seq {
                    Some(seq) => self.hub.gate.on_login_reply_error(seq, m),
                    None => {
                        self.hub.gate.on_login_error(m);
                        true
                    }
                };
                if shown {
                    self.sync_gate();
                }
            }
            Msg::Onboarded(p) => {
                // Message envoyé à l'accueil après « Terminer » (course) : la conversation
                // disparaît avec la porte, sa requête est arrêtée.
                if let Some(rid) = self.hub.onboarding.active.clone() {
                    self.send_cmd(Cmd::Cancel { request_id: rid });
                }
                self.set_theme(&p);
                self.hub.gate.on_profile(p);
                self.hub.gate.on_onboarded();
                self.sync_gate();
            }
            Msg::Send(c, text) => {
                if self.hub.send(c, &text) {
                    self.send_cmd(Cmd::Ask { conv: c, prompt: text });
                }
                self.refresh_conv(c);
            }
            Msg::CardAnswer(c, pid, ok) => {
                if let Some(request_id) = self.hub.conversation_mut(c).answer(&pid, ok) {
                    self.send_cmd(Cmd::Confirm { conv: Some(c), request_id, proposal_id: pid, approved: ok });
                }
                self.refresh_conv(c);
            }
            Msg::Stop(c) => {
                if let Some(rid) = self.hub.conversation(c).active.clone() {
                    self.send_cmd(Cmd::Cancel { request_id: rid });
                }
            }
            Msg::NewConversation => {
                if let Some(rid) = self.hub.assistant.active.clone() {
                    self.send_cmd(Cmd::Cancel { request_id: rid });
                }
                self.hub.reset(Conv::Assistant);
                self.send_cmd(Cmd::Reset { conv: Conv::Assistant });
                self.refresh_conv(Conv::Assistant);
            }
            Msg::CloseAssistant => {
                if let Some(a) = self.assistant.take() {
                    release(a.win);
                }
            }
            Msg::Choose(id) => {
                if let Some(provider) = ProviderKind::parse(&id) {
                    self.terminal_opened = None;
                    let seq = self.hub.gate.choose(provider);
                    self.send_cmd(Cmd::StartLogin { provider, seq });
                    self.sync_gate();
                }
            }
            Msg::GateBack => {
                self.hub.gate.back();
                self.sync_gate();
            }
            Msg::CompleteLogin(text) => {
                let text = text.trim();
                if let Some(provider) = self.hub.gate.login_provider()
                    && !text.is_empty()
                {
                    if text.len() > MAX_LOGIN_INPUT || text.chars().any(char::is_control) {
                        self.hub.gate.on_login_error("Texte collé invalide.".into());
                    } else {
                        self.hub.gate.error = None;
                        self.hub.gate.set_busy(true);
                        self.send_cmd(Cmd::CompleteLogin {
                            provider,
                            secret: text.to_string(),
                            seq: self.hub.gate.login_seq(),
                        });
                    }
                    self.sync_gate();
                }
            }
            Msg::OpenTerminal => {
                let cmd = match &self.hub.gate.step {
                    GateStep::Login { challenge: Some(c), .. } => c.terminal_command.clone(),
                    _ => None,
                };
                match cmd {
                    Some(cmd) => {
                        if let Err(e) = crate::session::open_terminal(&cmd) {
                            self.hub.gate.on_login_error(e);
                        }
                    }
                    None => self.hub.gate.on_login_error("Commande de connexion indisponible.".into()),
                }
                self.sync_gate();
            }
            Msg::CheckStatus | Msg::Retry => {
                self.hub.gate.error = None;
                self.send_cmd(Cmd::Refresh);
                self.sync_gate();
            }
            Msg::GoOnboarding => {
                self.hub.gate.go_onboarding();
                self.sync_gate();
            }
            Msg::Finish => {
                // Pas pendant une réponse : ses propositions n'auraient plus de fenêtre (le
                // bouton est grisé ; « Arrêter » d'abord).
                if self.hub.is_busy(Conv::Onboarding) {
                    return;
                }
                self.send_cmd(Cmd::FinishOnboarding);
            }
            Msg::CloseGate => {
                self.hub.gate.close();
                self.sync_gate();
            }
            Msg::Logout => {
                std::thread::spawn(|| {
                    if let Err(e) = crate::session::logout() {
                        post(Msg::LogoutFailed(e));
                    }
                });
            }
            Msg::LogoutFailed(e) => {
                self.hub.gate.error = Some(e);
                self.sync_gate();
            }
            Msg::DialogAnswer(ok) => {
                if let Some(p) = self.hub.answer_dialog() {
                    self.send_cmd(Cmd::Confirm {
                        conv: None,
                        request_id: p.request_id,
                        proposal_id: p.proposal_id,
                        approved: ok,
                    });
                }
                self.sync_dialog();
            }
            Msg::DialogArm(pid) => {
                if let Some(d) = &self.dialog
                    && d.proposal_id == pid
                {
                    d.win.set_armed(true);
                }
            }
            Msg::NotifyDismissed => self.next_notification(),
            Msg::NotifyExpired(serial) => {
                if self.notify.as_ref().is_some_and(|n| n.serial == serial) {
                    self.next_notification();
                }
            }
            Msg::SecretSave => self.save_secret(),
            Msg::SecretClose => {
                if let Some(s) = self.secret.take() {
                    release(s.win);
                }
            }
            Msg::ManageUsage => self.show_usage(),
            Msg::UsageClose => {
                if let Some(u) = self.usage.take() {
                    release(u.win);
                }
            }
            Msg::IntroDismiss => {
                if self.hub.plan_intro.dismiss()
                    && let Err(e) = crate::session::mark_plan_intro_seen(&self.intro_file)
                {
                    // Vue quand même pour cette session ; elle reviendrait au prochain démarrage.
                    eprintln!("osmose-shell : indicateur « forfait ChatGPT » non enregistré : {e}");
                }
                self.render_intro();
            }
        }
    }

    fn apply(&mut self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::Refresh(c) => self.refresh_conv(c),
                Effect::Reveal(Conv::Assistant) => {
                    if self.assistant.is_none() && !self.hub.gate.visible() {
                        self.show_assistant();
                    }
                }
                Effect::Reveal(Conv::Onboarding) => {}
                Effect::Gate => {
                    self.sync_gate();
                    self.sync_intro();
                    self.refresh_conv(Conv::Assistant);
                }
                Effect::Dialogs => self.sync_dialog(),
                Effect::Secret(s) => self.show_secret(s),
                Effect::Plan => {
                    self.refresh_conv(Conv::Assistant);
                    self.refresh_conv(Conv::Onboarding);
                    if let Some(u) = &self.usage {
                        u.win.set_limited(self.hub.plan_strip() == PlanStrip::Limited);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ thème

    fn set_theme(&mut self, p: &Profile) {
        self.dark = p.theme == ThemeKind::Dark;
        self.scale = if p.font_scale.is_finite() { p.font_scale.clamp(0.8, 2.0) } else { 1.0 };
        let (d, s) = (self.dark, self.scale);
        if let Some(a) = &self.assistant {
            apply_theme!(a.win, d, s);
        }
        if let Some(g) = &self.gate {
            apply_theme!(g.win, d, s);
        }
        if let Some(w) = &self.dialog {
            apply_theme!(w.win, d, s);
        }
        if let Some(w) = &self.notify {
            apply_theme!(w.win, d, s);
        }
        if let Some(w) = &self.secret {
            apply_theme!(w.win, d, s);
        }
        if let Some(w) = &self.usage {
            apply_theme!(w.win, d, s);
        }
        if let Some(w) = &self.intro {
            apply_theme!(w.win, d, s);
        }
    }

    // ------------------------------------------------------------ assistant

    fn status_line(&self) -> String {
        let line = account_line(self.hub.gate.link.as_ref());
        if !self.hub.gate.agent_reachable {
            "Agent Osmose injoignable".into()
        } else if line.is_empty() {
            "Compte IA non relié".into()
        } else {
            line
        }
    }

    fn toggle_assistant(&mut self) {
        let gate_known = self.gate_known();
        if gate_known && self.hub.gate.required() {
            // Rien n'est possible tant que la porte n'est pas franchie : on la remontre.
            if self.hub.gate.step == GateStep::Hidden {
                self.hub.gate.force_show();
            }
            if let Some(g) = &self.gate {
                show_window(&g.win);
            }
            self.sync_gate();
            return;
        }
        match self.assistant.take() {
            Some(a) => release(a.win),
            None => self.show_assistant(),
        }
    }

    fn show_assistant(&mut self) {
        let win = match AssistantWindow::new() {
            Ok(w) => w,
            Err(e) => {
                eprintln!("osmose-shell : fenêtre de l'assistant impossible : {e}");
                return;
            }
        };
        apply_theme!(win, self.dark, self.scale);
        let model = Rc::new(VecModel::<ChatEntry>::default());
        win.set_entries(ModelRc::from(model.clone()));
        win.on_send(|t| dispatch(Msg::Send(Conv::Assistant, t.to_string())));
        win.on_confirm(|id, ok| dispatch(Msg::CardAnswer(Conv::Assistant, id.to_string(), ok)));
        win.on_stop(|| dispatch(Msg::Stop(Conv::Assistant)));
        win.on_new_conversation(|| dispatch(Msg::NewConversation));
        win.on_dismiss(|| dispatch(Msg::CloseAssistant));
        win.on_manage_usage(|| dispatch(Msg::ManageUsage));
        win.window().on_close_requested(|| {
            dispatch(Msg::CloseAssistant);
            CloseRequestResponse::KeepWindowShown
        });
        let sf = win.window().scale_factor();
        let (w, h) = ((420.0 * sf) as i32, (640.0 * sf) as i32);
        win.window().set_size(PhysicalSize::new(w as u32, h as u32));
        if let Some((sw, sh)) = screen_size() {
            let x = (sw - w - MARGIN).max(0);
            let y = (sh - h - PANEL_HEIGHT - MARGIN).max(0);
            win.window().set_position(PhysicalPosition::new(x, y));
        }
        self.assistant = Some(AssistantUi { win, model });
        self.refresh_conv(Conv::Assistant);
        if let Some(a) = &self.assistant {
            show_window(&a.win);
            a.win.invoke_focus_input();
        }
    }

    fn refresh_conv(&mut self, c: Conv) {
        let busy = self.hub.is_busy(c);
        let plan = self.hub.plan_strip().code();
        match c {
            Conv::Assistant => {
                let status = self.status_line();
                let link = self.hub.gate.link.as_ref();
                let (mode, mode_text) = (AccountMode::of_link(link).code(), account_mode_line(link));
                if let Some(a) = &self.assistant {
                    update_model(&a.model, &self.hub.assistant.entries);
                    a.win.set_busy(busy);
                    a.win.set_waiting(self.hub.assistant.waiting_for_user());
                    a.win.set_status(status.into());
                    a.win.set_account_mode(mode);
                    a.win.set_account_mode_text(mode_text.into());
                    a.win.set_plan(plan);
                }
            }
            Conv::Onboarding => {
                if let Some(g) = &self.gate {
                    update_model(&g.chat, &self.hub.onboarding.entries);
                    g.win.set_chat_busy(busy);
                    g.win.set_chat_waiting(self.hub.onboarding.waiting_for_user());
                    g.win.set_plan(plan);
                }
            }
        }
    }

    // ------------------------------------------------------------ porte d'accès

    /// L'état du compte et du profil est-il connu (évite d'afficher la porte par erreur au démarrage) ?
    fn gate_known(&self) -> bool {
        let g = &self.hub.gate;
        !g.agent_reachable || (g.link.is_some() && g.profile.is_some())
    }

    fn create_gate(&self) -> Option<GateUi> {
        let win = match GateWindow::new() {
            Ok(w) => w,
            Err(e) => {
                eprintln!("osmose-shell : porte d'accès impossible : {e}");
                return None;
            }
        };
        apply_theme!(win, self.dark, self.scale);
        let providers: Vec<ProviderItem> = providers_in_order()
            .into_iter()
            .map(|p| ProviderItem { id: p.as_str().into(), label: p.label_fr().into(), billing: billing_fr(p).into() })
            .collect();
        win.set_providers(ModelRc::new(VecModel::from(providers)));
        let chat = Rc::new(VecModel::<ChatEntry>::default());
        win.set_chat(ModelRc::from(chat.clone()));
        win.on_choose(|id| dispatch(Msg::Choose(id.to_string())));
        win.on_back(|| dispatch(Msg::GateBack));
        win.on_complete_login(|t| dispatch(Msg::CompleteLogin(t.to_string())));
        win.on_open_terminal(|| dispatch(Msg::OpenTerminal));
        win.on_check_status(|| dispatch(Msg::CheckStatus));
        win.on_send(|t| dispatch(Msg::Send(Conv::Onboarding, t.to_string())));
        win.on_confirm(|id, ok| dispatch(Msg::CardAnswer(Conv::Onboarding, id.to_string(), ok)));
        win.on_stop(|| dispatch(Msg::Stop(Conv::Onboarding)));
        win.on_finish(|| dispatch(Msg::Finish));
        win.on_onboarding(|| dispatch(Msg::GoOnboarding));
        win.on_dismiss(|| dispatch(Msg::CloseGate));
        win.on_logout(|| dispatch(Msg::Logout));
        win.on_retry(|| dispatch(Msg::Retry));
        win.on_manage_usage(|| dispatch(Msg::ManageUsage));
        win.on_plan_intro_dismiss(|| dispatch(Msg::IntroDismiss));
        win.window().on_close_requested(|| {
            dispatch(Msg::CloseGate);
            CloseRequestResponse::KeepWindowShown
        });
        if let Some((sw, sh)) = screen_size() {
            win.window().set_position(PhysicalPosition::new(0, 0));
            win.window().set_size(PhysicalSize::new(sw.max(1) as u32, sh.max(1) as u32));
        }
        win.window().set_fullscreen(true);
        Some(GateUi { win, chat, qr_for: String::new() })
    }

    fn sync_gate(&mut self) {
        self.sync_gate_window();
        // La porte vient peut-être d'apparaître ou de disparaître : le dialogue la suit.
        self.render_intro();
    }

    fn sync_gate_window(&mut self) {
        let show = self.hub.gate.visible() && self.gate_known();
        if !show {
            if let Some(g) = self.gate.take() {
                release(g.win);
            }
            self.refresh_conv(Conv::Assistant);
            return;
        }
        if self.gate.is_none() {
            self.gate = self.create_gate();
            // L'assistant flottant passerait sous la porte plein écran.
            if let Some(a) = self.assistant.take() {
                release(a.win);
            }
        }
        let user = std::env::var("USER").unwrap_or_default();
        let gate = &self.hub.gate;
        let Some(g) = &mut self.gate else { return };
        let w = &g.win;
        w.set_linked(gate.linked());
        w.set_dismissable(gate.dismissable());
        w.set_error(gate.error.clone().unwrap_or_default().into());
        let account = account_line(gate.link.as_ref());
        w.set_account_label(if account.is_empty() {
            SharedString::new()
        } else {
            format!("Relié : {account}").into()
        });
        w.set_account_mode(AccountMode::of_link(gate.link.as_ref()).code());
        w.set_account_mode_text(account_mode_line(gate.link.as_ref()).into());
        match &gate.step {
            GateStep::Hidden | GateStep::Choose => w.set_step(0),
            GateStep::Onboarding => w.set_step(2),
            GateStep::Login { provider, challenge, busy } => {
                w.set_step(1);
                w.set_busy(*busy);
                w.set_login_title(format!("Connexion : {}", short_name_fr(*provider)).into());
                let mode = login_mode(*provider, challenge.as_ref());
                w.set_login_mode(match mode {
                    LoginMode::Browser => 0,
                    LoginMode::Terminal => 1,
                    LoginMode::ApiKey => 2,
                });
                let c = challenge.clone().unwrap_or_default();
                w.set_instructions(c.instructions_fr.as_str().into());
                let url = c.authorize_url.clone().unwrap_or_default();
                if g.qr_for != url {
                    match qr_image(&url, 244).filter(|_| !url.is_empty()) {
                        Some(img) => {
                            w.set_qr(img);
                            w.set_has_qr(true);
                        }
                        None => w.set_has_qr(false),
                    }
                    g.qr_for = url.clone();
                }
                w.set_authorize_url(url.into());
                w.set_ssh_tip(c.callback_port.map(|port| ssh_tip(port, &user)).unwrap_or_default().into());
                w.set_accepts_paste(c.accepts_callback_paste);
                w.set_terminal_command(c.terminal_command.as_ref().map(|v| v.join(" ")).unwrap_or_default().into());
            }
        }
        show_window(w);
        // Accueil : l'assistant pose ses questions dès l'ouverture.
        let greet = gate.step == GateStep::Onboarding
            && self.hub.onboarding.entries.is_empty()
            && !self.hub.is_busy(Conv::Onboarding);
        if greet && self.hub.send(Conv::Onboarding, ONBOARDING_GREETING) {
            self.send_cmd(Cmd::Ask { conv: Conv::Onboarding, prompt: ONBOARDING_GREETING.into() });
        }
        self.refresh_conv(Conv::Onboarding);
    }

    // ------------------------------------------------------------ dialogues de confirmation

    fn requester_fr(p: &ToolProposal) -> String {
        let who = match p.origin {
            ProposalOrigin::External => {
                "Demande d'un programme externe (client MCP, par exemple le mode Claude (abonnement) dans le terminal)"
            }
            ProposalOrigin::Shell => "Demande de l'assistant Osmose (hors de cette fenêtre)",
            ProposalOrigin::Cli => "Demande du terminal",
        };
        format!("{who} — outil « {} »", crate::backend::clean_text(&p.tool, 64))
    }

    fn sync_dialog(&mut self) {
        let Some(p) = self.hub.dialogs.front().cloned() else {
            if let Some(d) = self.dialog.take() {
                release(d.win);
            }
            return;
        };
        if self.dialog.as_ref().is_some_and(|d| d.proposal_id == p.proposal_id) {
            if let Some(d) = &self.dialog {
                d.win.set_pending(self.hub.dialogs.len() as i32);
            }
            return;
        }
        if self.dialog.is_none() {
            let win = match ConfirmWindow::new() {
                Ok(w) => w,
                Err(e) => {
                    eprintln!("osmose-shell : dialogue impossible : {e}");
                    return;
                }
            };
            apply_theme!(win, self.dark, self.scale);
            win.on_answer(|ok| dispatch(Msg::DialogAnswer(ok)));
            win.window().on_close_requested(|| {
                dispatch(Msg::DialogAnswer(false));
                CloseRequestResponse::KeepWindowShown
            });
            self.dialog = Some(DialogUi { win, proposal_id: String::new() });
        }
        let Some(d) = &mut self.dialog else { return };
        d.proposal_id = p.proposal_id.clone();
        d.win.set_summary(p.summary_fr.as_str().into());
        d.win.set_requester(Self::requester_fr(&p).into());
        let details = serde_json::to_string_pretty(&p.invocation).unwrap_or_default();
        d.win.set_details(crate::backend::clean_text(&details, 1200).into());
        d.win.set_pending(self.hub.dialogs.len() as i32);
        d.win.set_armed(false);
        if let Some((sw, sh)) = screen_size() {
            let sf = d.win.window().scale_factor();
            let w = (460.0 * sf) as i32;
            d.win.window().set_position(PhysicalPosition::new(((sw - w) / 2).max(0), (sh / 4).max(0)));
        }
        show_window(&d.win);
        // Échap refuse sans clic préalable dans le dialogue.
        d.win.invoke_grab_keys();
        let pid = p.proposal_id;
        slint::Timer::single_shot(ARM_DELAY, move || dispatch(Msg::DialogArm(pid)));
    }

    // ------------------------------------------------------------ notifications

    fn push_notification(&mut self, title: String, body: String) {
        if self.notifications.len() >= MAX_PENDING_NOTIFICATIONS {
            self.notifications.pop_front();
        }
        self.notifications.push_back((title, body));
        if self.notify.is_none() {
            self.next_notification();
        }
    }

    fn next_notification(&mut self) {
        let Some((title, body)) = self.notifications.pop_front() else {
            if let Some(n) = self.notify.take() {
                release(n.win);
            }
            return;
        };
        if self.notify.is_none() {
            let win = match create_passive(NotifyWindow::new) {
                Ok(w) => w,
                Err(e) => {
                    eprintln!("osmose-shell : notification impossible : {e}");
                    return;
                }
            };
            apply_theme!(win, self.dark, self.scale);
            win.on_dismissed(|| dispatch(Msg::NotifyDismissed));
            self.notify = Some(NotifyUi { win, serial: 0 });
        }
        self.notify_serial += 1;
        let serial = self.notify_serial;
        let Some(n) = &mut self.notify else { return };
        n.serial = serial;
        n.win.set_heading(title.into());
        n.win.set_body(body.into());
        if let Some((sw, _)) = screen_size() {
            let sf = n.win.window().scale_factor();
            let w = (380.0 * sf) as i32;
            n.win.window().set_position(PhysicalPosition::new((sw - w - MARGIN).max(0), MARGIN));
        }
        show_window(&n.win);
        slint::Timer::single_shot(NOTIFY_DURATION, move || dispatch(Msg::NotifyExpired(serial)));
    }

    // ------------------------------------------------------------ forfait ChatGPT

    /// Centre une fenêtre de largeur logique `width` sur l'écran (tiers supérieur).
    fn center<T: ComponentHandle>(w: &T, width: f32) {
        if let Some((sw, sh)) = screen_size() {
            let px = (width * w.window().scale_factor()) as i32;
            w.window().set_position(PhysicalPosition::new(((sw - px) / 2).max(0), (sh / 5).max(0)));
        }
    }

    /// « Vous utilisez votre forfait ChatGPT » : à la première liaison ChatGPT vue, jamais après.
    fn sync_intro(&mut self) {
        if self.hub.plan_intro.on_link(self.hub.gate.link.as_ref()) != IntroChange::Nothing {
            self.render_intro();
        }
    }

    /// Montre le dialogue là où il sera vu : en calque dans la porte d'accès quand elle est à
    /// l'écran (une seconde fenêtre passerait sous la porte plein écran, voir
    /// `GateWindow.plan-intro`), sinon dans sa propre fenêtre.
    fn render_intro(&mut self) {
        let showing = self.hub.plan_intro.showing;
        if let Some(g) = &self.gate {
            g.win.set_plan_intro(showing);
        }
        if !showing || self.gate.is_some() {
            if let Some(i) = self.intro.take() {
                release(i.win);
            }
            return;
        }
        if self.intro.is_some() {
            return;
        }
        let win = match PlanIntroWindow::new() {
            Ok(w) => w,
            Err(e) => {
                eprintln!("osmose-shell : fenêtre « forfait ChatGPT » impossible : {e}");
                return;
            }
        };
        apply_theme!(win, self.dark, self.scale);
        win.on_dismiss(|| dispatch(Msg::IntroDismiss));
        win.window().on_close_requested(|| {
            dispatch(Msg::IntroDismiss);
            CloseRequestResponse::KeepWindowShown
        });
        Self::center(&win, 500.0);
        show_window(&win);
        win.invoke_grab_keys();
        self.intro = Some(IntroUi { win });
    }

    /// « Gérer l'utilisation » : adresse des réglages ChatGPT affichée, copiée et en code QR.
    fn show_usage(&mut self) {
        if self.usage.is_none() {
            let win = match UsageWindow::new() {
                Ok(w) => w,
                Err(e) => {
                    eprintln!("osmose-shell : fenêtre « Gérer l'utilisation » impossible : {e}");
                    return;
                }
            };
            apply_theme!(win, self.dark, self.scale);
            win.set_url(CHATGPT_USAGE_URL.into());
            match qr_image(CHATGPT_USAGE_URL, 204) {
                Some(img) => {
                    win.set_qr(img);
                    win.set_has_qr(true);
                }
                None => win.set_has_qr(false),
            }
            win.on_dismiss(|| dispatch(Msg::UsageClose));
            win.window().on_close_requested(|| {
                dispatch(Msg::UsageClose);
                CloseRequestResponse::KeepWindowShown
            });
            Self::center(&win, 700.0);
            self.usage = Some(UsageUi { win });
        }
        let Some(u) = &self.usage else { return };
        u.win.set_limited(self.hub.plan_strip() == PlanStrip::Limited);
        show_window(&u.win);
        // Copie dans le presse-papiers X (partagé avec le client RDP), puis Échap ferme.
        u.win.invoke_copy_url();
        u.win.invoke_grab_keys();
    }

    // ------------------------------------------------------------ données confidentielles

    fn show_secret(&mut self, s: Secret) {
        if let Some(old) = self.secret.take() {
            release(old.win);
        }
        let win = match SecretWindow::new() {
            Ok(w) => w,
            Err(e) => {
                eprintln!("osmose-shell : fenêtre impossible : {e}");
                return;
            }
        };
        apply_theme!(win, self.dark, self.scale);
        win.set_heading(s.title.as_str().into());
        win.set_content(s.text.as_str().into());
        // Le code QR n'a de sens que pour une configuration (WireGuard) à scanner.
        match s.filename.as_ref().and_then(|_| qr_image(&s.text, 264)) {
            Some(img) => {
                win.set_qr(img);
                win.set_has_qr(true);
            }
            None => win.set_has_qr(false),
        }
        win.set_can_save(s.filename.is_some());
        win.on_save(|| dispatch(Msg::SecretSave));
        win.on_dismiss(|| dispatch(Msg::SecretClose));
        win.window().on_close_requested(|| {
            dispatch(Msg::SecretClose);
            CloseRequestResponse::KeepWindowShown
        });
        show_window(&win);
        self.secret = Some(SecretUi { win, secret: s });
    }

    fn save_secret(&mut self) {
        let Some(s) = &self.secret else { return };
        let Some(name) = &s.secret.filename else {
            return;
        };
        // Jamais à la racine du dossier personnel : dans la configuration d'Osmose (0700),
        // invisible des programmes Windows et hors des dossiers que l'on partage.
        let config = osmose_proto::paths::user_config_dir();
        let saved = crate::session::devices_dir(&config)
            .and_then(|dir| crate::session::save_private(&dir, name, &s.secret.text));
        let msg: SharedString = match saved {
            Ok(p) => format!("Enregistré dans {} (lisible par vous seul).", p.display()).into(),
            Err(e) => e.into(),
        };
        s.win.set_saved(msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_requester_label_follows_naming_rules() {
        // Règles de marque : jamais « Claude Code » dans un libellé d'Osmose.
        for origin in [ProposalOrigin::External, ProposalOrigin::Shell, ProposalOrigin::Cli] {
            let p = ToolProposal {
                request_id: "r".into(),
                proposal_id: "p".into(),
                origin,
                tool: "install_packages".into(),
                invocation: serde_json::Value::Null,
                summary_fr: String::new(),
            };
            let label = App::requester_fr(&p);
            assert!(!label.contains("Claude Code"), "{label}");
            assert!(label.ends_with("outil « install_packages »"), "{label}");
        }
    }

    #[test]
    fn only_the_window_created_as_passive_is_passive() {
        // La fenêtre créée par `create_passive` voit l'indication…
        let seen: Result<bool, slint::PlatformError> = create_passive(|| Ok(take_passive()));
        assert!(seen.unwrap());
        // … et elle ne déborde ni sur la suivante, ni après un échec de création.
        assert!(!take_passive());
        let failed: Result<(), slint::PlatformError> =
            create_passive(|| Err(slint::PlatformError::Other("échec".into())));
        assert!(failed.is_err());
        assert!(!take_passive());
    }
}
