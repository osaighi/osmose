//! Logique de présentation sans interface graphique (testable) : porte d'accès,
//! conversations, routage des propositions d'action.

use std::collections::HashMap;

use osmose_proto::assistant::{LinkStatus, LoginChallenge, ProposalOrigin, ProviderKind, ToolProposal};
use osmose_proto::profile::Profile;

/// Conversation utilisée par la fenêtre de l'assistant.
pub const ASSISTANT_CONVERSATION: &str = "assistant";
/// Conversation d'accueil (porte d'accès).
pub const ONBOARDING_CONVERSATION: &str = "onboarding";
/// Premier message envoyé automatiquement à l'ouverture de l'accueil.
pub const ONBOARDING_GREETING: &str =
    "Bonjour ! Je viens de relier mon compte IA. Aide-moi à adapter Osmose à mes besoins.";
/// Nombre maximal d'entrées conservées par conversation.
pub const MAX_ENTRIES: usize = 200;
/// Taille maximale d'un texte affiché (une réponse très longue est tronquée).
pub const MAX_TEXT: usize = 64 * 1024;

// ------------------------------------------------------------------ fournisseurs

/// Explication courte de la facturation (affichée sous chaque bouton de la porte).
pub fn billing_fr(p: ProviderKind) -> &'static str {
    match p {
        ProviderKind::Chatgpt => {
            "Utilise votre forfait ChatGPT (Plus, Pro…) : les requêtes d'Osmose sont décomptées de l'utilisation \
             incluse dans votre forfait (ou de vos crédits ChatGPT). Vous gérez cette utilisation dans les \
             réglages de ChatGPT."
        }
        ProviderKind::ClaudeSubscription => {
            "Utilise votre abonnement Claude Pro ou Max via l'application officielle d'Anthropic, dans un \
             terminal. L'usage est décompté de votre forfait."
        }
        ProviderKind::ClaudeConsole => {
            "Compte Claude Console (développeurs) : facturation à l'usage, selon les jetons consommés."
        }
        ProviderKind::OpenaiApiKey => "Clé API de la plateforme OpenAI : facturation à l'usage sur votre compte.",
        ProviderKind::AnthropicApiKey => "Clé API Anthropic : facturation à l'usage sur votre compte Claude Console.",
    }
}

/// Nom court du fournisseur (badge, barre d'état, titre de connexion) ; le libellé de bouton
/// `label_fr` (« Continuer avec ChatGPT ») ne convient qu'au choix initial.
pub fn short_name_fr(p: ProviderKind) -> &'static str {
    match p {
        ProviderKind::Chatgpt => "ChatGPT",
        ProviderKind::ClaudeSubscription => "Claude (abonnement)",
        ProviderKind::ClaudeConsole => "Claude Console",
        ProviderKind::OpenaiApiKey => "OpenAI (clé API)",
        ProviderKind::AnthropicApiKey => "Anthropic (clé API)",
    }
}

/// Description du compte relié (« ChatGPT · c***@example.com »), vide si aucun.
pub fn account_line(link: Option<&LinkStatus>) -> String {
    match link {
        Some(l) if l.linked => {
            let p = l.provider.map(short_name_fr).unwrap_or("Compte IA");
            match l.account_label.as_deref().map(str::trim) {
                Some(a) if !a.is_empty() => {
                    format!("{p} · {}", a.chars().take(80).collect::<String>())
                }
                _ => p.to_string(),
            }
        }
        _ => String::new(),
    }
}

/// Mode de facturation du compte actif. Partout où le compte est affiché, le forfait ChatGPT
/// se distingue (texte et style) des abonnements Claude et de la facturation à l'usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountMode {
    /// Aucun compte relié.
    None,
    /// « Sign in with ChatGPT » : requêtes décomptées du forfait ChatGPT.
    ChatgptPlan,
    /// Abonnement Claude Pro/Max (application officielle).
    ClaudePlan,
    /// Claude Console ou clé API : facturation à l'usage.
    PayAsYouGo,
}

impl AccountMode {
    pub fn of(provider: ProviderKind) -> Self {
        match provider {
            ProviderKind::Chatgpt => Self::ChatgptPlan,
            ProviderKind::ClaudeSubscription => Self::ClaudePlan,
            ProviderKind::ClaudeConsole | ProviderKind::OpenaiApiKey | ProviderKind::AnthropicApiKey => {
                Self::PayAsYouGo
            }
        }
    }

    /// Mode du compte relié (`None` sans compte ou fournisseur inconnu).
    pub fn of_link(link: Option<&LinkStatus>) -> Self {
        match link {
            Some(l) if l.linked => l.provider.map_or(Self::None, Self::of),
            _ => Self::None,
        }
    }

    /// Code pour l'interface Slint (`account-mode`).
    pub fn code(self) -> i32 {
        match self {
            Self::None => 0,
            Self::ChatgptPlan => 1,
            Self::ClaudePlan => 2,
            Self::PayAsYouGo => 3,
        }
    }
}

/// Mode de facturation en clair (pastille à côté du compte).
pub fn account_mode_fr(p: ProviderKind) -> &'static str {
    match p {
        ProviderKind::Chatgpt => "Forfait ChatGPT",
        ProviderKind::ClaudeSubscription => "Abonnement Claude Pro/Max",
        ProviderKind::ClaudeConsole => "Claude Console · facturation à l'usage",
        ProviderKind::OpenaiApiKey => "Clé API OpenAI · facturation à l'usage",
        ProviderKind::AnthropicApiKey => "Clé API Anthropic · facturation à l'usage",
    }
}

/// Pastille du compte relié, vide si aucun.
pub fn account_mode_line(link: Option<&LinkStatus>) -> String {
    match link {
        Some(l) if l.linked => l.provider.map(account_mode_fr).unwrap_or_default().to_string(),
        _ => String::new(),
    }
}

// ------------------------------------------------------------------ forfait ChatGPT

/// Réglages d'utilisation du forfait ChatGPT (« Gérer l'utilisation »). L'image n'a pas de
/// navigateur : l'adresse est affichée, copiée et proposée en code QR.
pub const CHATGPT_USAGE_URL: &str = "https://chatgpt.com/settings/usage";

/// Débuts (en minuscules) du message `Failed` d'une limite d'utilisation.
///
/// Couplage avec les autres composants (pas de code d'erreur structuré dans le signal
/// `Failed(request_id, message)` du contrat) : `osmosed` émet `message = AiError::to_string()`
/// (`core.rs`, `run_request`) et `osmose_ai::AiError::UsageLimit(détail)` s'affiche
/// `osmose_proto::assistant::USAGE_LIMIT_PREFIX` + détail (`osmose-ai/src/error.rs`). Avec ChatGPT,
/// `subscription_sharing_usage_limit_exceeded`, `rate_limit_exceeded` et les 429 deviennent
/// `UsageLimit` (`osmose-ai/src/responses.rs`). Le test `usage_limit_coupling_with_osmose_ai`
/// vérifie ce texte avec la vraie crate ; l'ancienne forme « Limite d'usage atteinte » reste
/// acceptée (messages émis par un osmosed plus ancien pendant une mise à jour).
pub const USAGE_LIMIT_PREFIXES: [&str; 2] = ["limite d'usage atteinte", "limite d'utilisation atteinte"];

/// Le message d'échec annonce-t-il une limite d'utilisation ?
pub fn is_usage_limit(message: &str) -> bool {
    let m = message.trim_start_matches(|c: char| !c.is_alphanumeric()).to_lowercase().replace('’', "'");
    USAGE_LIMIT_PREFIXES.iter().any(|p| m.starts_with(p)) || m.contains("subscription_sharing_usage_limit_exceeded")
}

/// Limite d'utilisation du forfait ChatGPT : limite atteinte avec ChatGPT comme compte actif
/// (ou message qui renvoie aux réglages d'utilisation de ChatGPT).
pub fn is_chatgpt_usage_limit(message: &str, provider: Option<ProviderKind>) -> bool {
    is_usage_limit(message)
        && (provider == Some(ProviderKind::Chatgpt) || message.contains("chatgpt.com/settings/usage"))
}

/// Bandeau près de la zone de saisie (`plan` dans l'interface).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStrip {
    /// Pas de forfait ChatGPT actif : pas de bandeau.
    Hidden,
    /// « Utilise le forfait ChatGPT » + « Gérer l'utilisation ».
    InUse,
    /// « Limite d'utilisation atteinte » + « Gérer l'utilisation » (action principale).
    Limited,
}

impl PlanStrip {
    pub fn code(self) -> i32 {
        match self {
            Self::Hidden => 0,
            Self::InUse => 1,
            Self::Limited => 2,
        }
    }
}

/// Changement d'affichage de la fenêtre « Vous utilisez votre forfait ChatGPT ».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntroChange {
    Show,
    Hide,
    Nothing,
}

/// Fenêtre « Vous utilisez votre forfait ChatGPT » : montrée une seule fois, la première
/// fois que le shell voit un compte ChatGPT relié (connexion par la porte d'accès ou par
/// `osm login chatgpt`), jamais aux liaisons suivantes. `seen` est enregistré sur disque à la
/// fermeture (« Compris »).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanIntro {
    pub seen: bool,
    pub showing: bool,
}

impl PlanIntro {
    pub fn new(seen: bool) -> Self {
        Self { seen, showing: false }
    }

    /// Nouveau statut de liaison.
    pub fn on_link(&mut self, link: Option<&LinkStatus>) -> IntroChange {
        let chatgpt = AccountMode::of_link(link) == AccountMode::ChatgptPlan;
        if chatgpt && !self.seen && !self.showing {
            self.showing = true;
            IntroChange::Show
        } else if !chatgpt && self.showing {
            // Compte délié ou changé avant « Compris » : la fenêtre n'a plus d'objet (elle
            // reviendra à la prochaine liaison ChatGPT).
            self.showing = false;
            IntroChange::Hide
        } else {
            IntroChange::Nothing
        }
    }

    /// « Compris » (ou fermeture) ; `true` si l'indicateur doit être enregistré.
    pub fn dismiss(&mut self) -> bool {
        if !self.showing {
            return false;
        }
        self.showing = false;
        self.seen = true;
        true
    }
}

/// Fournisseurs dans l'ordre d'affichage (« Continuer avec ChatGPT » en premier).
pub fn providers_in_order() -> Vec<ProviderKind> {
    let mut v: Vec<ProviderKind> = ProviderKind::ALL.to_vec();
    v.sort_by_key(|p| usize::from(*p != ProviderKind::Chatgpt));
    v
}

/// Mode de connexion d'un fournisseur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginMode {
    /// Lien d'autorisation (navigateur) + URL de retour à coller.
    Browser,
    /// Commande officielle dans un terminal.
    Terminal,
    /// Clé API saisie dans un champ masqué.
    ApiKey,
}

pub fn login_mode(p: ProviderKind, challenge: Option<&LoginChallenge>) -> LoginMode {
    if let Some(c) = challenge {
        if c.terminal_command.as_ref().is_some_and(|t| !t.is_empty()) {
            return LoginMode::Terminal;
        }
        if c.authorize_url.is_some() {
            return LoginMode::Browser;
        }
    }
    match p {
        ProviderKind::Chatgpt => LoginMode::Browser,
        ProviderKind::ClaudeSubscription | ProviderKind::ClaudeConsole => LoginMode::Terminal,
        ProviderKind::OpenaiApiKey | ProviderKind::AnthropicApiKey => LoginMode::ApiKey,
    }
}

/// Astuce de tunnel SSH pour ouvrir le lien depuis l'ordinateur de l'utilisateur.
pub fn ssh_tip(port: u16, user: &str) -> String {
    let user: String = user.chars().filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c)).take(32).collect();
    let user = if user.is_empty() { "utilisateur".to_string() } else { user };
    format!(
        "Le navigateur doit pouvoir joindre ce serveur sur le port {port}. Depuis votre ordinateur, ouvrez d'abord \
         un tunnel : ssh -L {port}:127.0.0.1:{port} {user}@<adresse-du-serveur> — puis ouvrez le lien. Sinon, \
         copiez ici l'adresse affichée par le navigateur après la connexion (elle commence par \
         http://127.0.0.1:{port}/auth/callback)."
    )
}

// ------------------------------------------------------------------ porte d'accès

/// Étape de la porte d'accès.
#[derive(Debug, Clone, PartialEq)]
pub enum GateStep {
    /// Porte fermée.
    Hidden,
    /// Choix du compte IA.
    Choose,
    /// Connexion en cours pour un fournisseur.
    Login { provider: ProviderKind, challenge: Option<LoginChallenge>, busy: bool },
    /// Conversation d'accueil.
    Onboarding,
}

/// État de la porte d'accès.
#[derive(Debug, Clone, PartialEq)]
pub struct Gate {
    pub step: GateStep,
    pub link: Option<LinkStatus>,
    pub profile: Option<Profile>,
    /// Ouverte explicitement (`--gate`, `ShowGate`) : reste ouverte jusqu'à fermeture.
    pub forced: bool,
    /// Message d'erreur (français) affiché dans la porte.
    pub error: Option<String>,
    /// L'agent Osmose est-il joignable ?
    pub agent_reachable: bool,
    /// Numéro de la tentative de connexion en cours : chaque choix de fournisseur (et chaque
    /// retour au choix) l'incrémente ; une réponse d'une tentative abandonnée est ignorée.
    login_seq: u64,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            step: GateStep::Hidden,
            link: None,
            profile: None,
            forced: false,
            error: None,
            agent_reachable: true,
            login_seq: 0,
        }
    }
}

impl Gate {
    pub fn linked(&self) -> bool {
        self.link.as_ref().is_some_and(|l| l.linked)
    }

    pub fn onboarded(&self) -> bool {
        self.profile.as_ref().is_some_and(|p| p.onboarded)
    }

    /// Fournisseur du compte relié.
    pub fn active_provider(&self) -> Option<ProviderKind> {
        self.link.as_ref().filter(|l| l.linked).and_then(|l| l.provider)
    }

    /// La porte est-elle requise (compte non lié ou accueil non terminé, d'après le dernier état
    /// connu) ? Un agent momentanément injoignable en cours de session ne bloque pas le bureau.
    pub fn required(&self) -> bool {
        !self.linked() || !self.onboarded()
    }

    pub fn visible(&self) -> bool {
        self.step != GateStep::Hidden
    }

    /// La porte peut-elle être fermée par l'utilisateur ?
    pub fn dismissable(&self) -> bool {
        self.linked() && self.onboarded()
    }

    /// Étape « naturelle » selon l'état courant (sans action en cours).
    fn natural_step(&self) -> GateStep {
        if !self.linked() || (!self.agent_reachable && !self.onboarded()) {
            GateStep::Choose
        } else if !self.onboarded() {
            GateStep::Onboarding
        } else if self.forced {
            GateStep::Choose
        } else {
            GateStep::Hidden
        }
    }

    /// Recalcule l'étape après un changement d'état extérieur.
    fn settle(&mut self) {
        self.step = match &self.step {
            // Une connexion en cours reste affichée tant que le compte n'est pas lié.
            GateStep::Login { .. } if !self.linked() && self.agent_reachable => self.step.clone(),
            GateStep::Login { .. } => self.natural_step(),
            // L'accueil continue tant que le compte reste lié.
            GateStep::Onboarding if self.linked() && self.agent_reachable && !self.onboarded() => GateStep::Onboarding,
            // Porte forcée et compte lié : l'utilisateur décide (rester sur le choix).
            GateStep::Choose if self.forced && self.linked() => GateStep::Choose,
            _ => self.natural_step(),
        };
    }

    /// Nouveau statut de liaison (`LinkStatus` ou signal `link_changed`).
    pub fn on_link(&mut self, link: LinkStatus) {
        let was_linked = self.linked();
        self.agent_reachable = true;
        if link.linked && !was_linked {
            self.error = None;
        }
        self.link = Some(link);
        self.settle();
    }

    pub fn on_profile(&mut self, profile: Profile) {
        self.agent_reachable = true;
        self.profile = Some(profile);
        self.settle();
    }

    /// L'agent ne répond pas.
    pub fn on_agent_unreachable(&mut self, msg: String) {
        self.agent_reachable = false;
        self.error = Some(msg);
        self.settle();
    }

    /// Ouverture explicite.
    pub fn force_show(&mut self) {
        self.forced = true;
        if self.step == GateStep::Hidden {
            self.step = if self.linked() && !self.onboarded() { GateStep::Onboarding } else { GateStep::Choose };
        }
    }

    /// L'utilisateur choisit un fournisseur ; renvoie le numéro de la tentative, à joindre à
    /// `StartLogin` / `CompleteLogin` pour reconnaître leurs réponses.
    pub fn choose(&mut self, provider: ProviderKind) -> u64 {
        self.error = None;
        self.login_seq += 1;
        self.step = GateStep::Login { provider, challenge: None, busy: true };
        self.login_seq
    }

    /// Numéro de la tentative de connexion en cours.
    pub fn login_seq(&self) -> u64 {
        self.login_seq
    }

    /// La réponse de la tentative `seq` concerne-t-elle l'écran de connexion affiché ?
    fn current_login(&self, seq: u64) -> Option<ProviderKind> {
        match &self.step {
            GateStep::Login { provider, .. } if seq == self.login_seq => Some(*provider),
            _ => None,
        }
    }

    /// Défi de connexion reçu pour la tentative `seq`. Ignoré (`false`) s'il arrive trop tard
    /// (autre fournisseur choisi entre-temps, retour au choix) ou s'il annonce un autre
    /// fournisseur que celui choisi : il ne doit ni changer l'écran ni ouvrir de terminal.
    pub fn on_challenge(&mut self, seq: u64, challenge: LoginChallenge) -> bool {
        let Some(provider) = self.current_login(seq) else {
            return false;
        };
        if challenge.provider.is_some_and(|p| p != provider) {
            return false;
        }
        self.step = GateStep::Login { provider, challenge: Some(challenge), busy: false };
        true
    }

    /// Une opération locale de l'écran courant a échoué (terminal, texte collé…).
    pub fn on_login_error(&mut self, msg: String) {
        if let GateStep::Login { busy, .. } = &mut self.step {
            *busy = false;
        }
        self.error = Some(msg);
    }

    /// Échec de `StartLogin` / `CompleteLogin` pour la tentative `seq` ; ignoré (`false`)
    /// si cette tentative a été abandonnée.
    pub fn on_login_reply_error(&mut self, seq: u64, msg: String) -> bool {
        if self.current_login(seq).is_none() {
            return false;
        }
        self.on_login_error(msg);
        true
    }

    /// Soumission (URL de retour ou clé) en cours.
    pub fn set_busy(&mut self, b: bool) {
        if let GateStep::Login { busy, .. } = &mut self.step {
            *busy = b;
        }
    }

    pub fn back(&mut self) {
        if matches!(self.step, GateStep::Login { .. } | GateStep::Onboarding) {
            self.error = None;
            // Les réponses de la tentative abandonnée seront ignorées.
            self.login_seq += 1;
            self.step = GateStep::Choose;
        }
    }

    /// La conversation d'accueil est-elle à l'écran ?
    pub fn onboarding_shown(&self) -> bool {
        self.step == GateStep::Onboarding
    }

    /// « Accueil » depuis le choix (compte déjà lié).
    pub fn go_onboarding(&mut self) {
        if self.linked() {
            self.error = None;
            self.step = GateStep::Onboarding;
        }
    }

    /// Accueil terminé (`onboarded = true` enregistré).
    pub fn on_onboarded(&mut self) {
        if let Some(p) = &mut self.profile {
            p.onboarded = true;
        }
        self.forced = false;
        self.settle();
    }

    /// Fermeture demandée par l'utilisateur ; refusée tant que la porte est requise.
    pub fn close(&mut self) -> bool {
        if !self.dismissable() {
            return false;
        }
        self.forced = false;
        self.error = None;
        self.step = GateStep::Hidden;
        true
    }

    /// Défi affiché (étape de connexion).
    pub fn step_challenge(&self) -> Option<&LoginChallenge> {
        match &self.step {
            GateStep::Login { challenge, .. } => challenge.as_ref(),
            _ => None,
        }
    }

    /// Fournisseur sélectionné (étape de connexion).
    pub fn login_provider(&self) -> Option<ProviderKind> {
        match &self.step {
            GateStep::Login { provider, .. } => Some(*provider),
            _ => None,
        }
    }
}

// ------------------------------------------------------------------ conversations

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    User,
    Assistant,
    Activity,
    Proposal,
    Error,
    Notice,
    /// Limite d'utilisation du forfait ChatGPT atteinte (carte « Gérer l'utilisation »).
    UsageLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardState {
    None,
    Pending,
    Approved,
    Refused,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: EntryKind,
    pub text: String,
    pub request_id: String,
    pub proposal_id: String,
    pub state: CardState,
}

impl Entry {
    fn new(kind: EntryKind, request_id: &str, text: &str) -> Self {
        Self {
            kind,
            text: clip(text),
            request_id: request_id.to_string(),
            proposal_id: String::new(),
            state: CardState::None,
        }
    }
}

fn clip(s: &str) -> String {
    if s.len() <= MAX_TEXT {
        return s.to_string();
    }
    let mut end = MAX_TEXT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Conversation affichée (assistant ou accueil).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conversation {
    pub entries: Vec<Entry>,
    /// Requête en cours (une seule à la fois par conversation).
    pub active: Option<String>,
    /// Nombre de modifications (pour savoir s'il faut rafraîchir l'affichage).
    pub revision: u64,
}

impl Conversation {
    fn push(&mut self, e: Entry) {
        self.entries.push(e);
        if self.entries.len() > MAX_ENTRIES {
            let excess = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(..excess);
        }
        self.revision += 1;
    }

    pub fn busy(&self) -> bool {
        self.active.is_some()
    }

    /// Une carte attend-elle la réponse de l'utilisateur ?
    pub fn waiting_for_user(&self) -> bool {
        self.entries.iter().any(|e| e.state == CardState::Pending)
    }

    /// L'utilisateur envoie un message ; `false` si une requête est déjà en cours ou si le texte est vide.
    pub fn user_message(&mut self, text: &str) -> bool {
        if self.busy() || text.trim().is_empty() {
            return false;
        }
        self.push(Entry::new(EntryKind::User, "", text.trim()));
        true
    }

    /// `Ask` a renvoyé un identifiant de requête.
    pub fn started(&mut self, request_id: &str) {
        self.active = Some(request_id.to_string());
        self.revision += 1;
    }

    /// `Ask` a échoué.
    pub fn start_failed(&mut self, msg: &str) {
        self.active = None;
        self.push(Entry::new(EntryKind::Error, "", msg));
    }

    pub fn owns(&self, request_id: &str) -> bool {
        self.active.as_deref() == Some(request_id) || self.entries.iter().any(|e| e.request_id == request_id)
    }

    pub fn delta(&mut self, request_id: &str, text: &str) {
        match self.entries.last_mut() {
            Some(last) if last.kind == EntryKind::Assistant && last.request_id == request_id => {
                if last.text.len() + text.len() <= MAX_TEXT {
                    last.text.push_str(text);
                }
                self.revision += 1;
            }
            _ => self.push(Entry::new(EntryKind::Assistant, request_id, text)),
        }
    }

    pub fn activity(&mut self, request_id: &str, summary: &str) {
        self.push(Entry::new(EntryKind::Activity, request_id, summary));
    }

    pub fn proposal(&mut self, p: &ToolProposal) {
        if self.entries.iter().any(|e| e.proposal_id == p.proposal_id) {
            return;
        }
        let mut e = Entry::new(EntryKind::Proposal, &p.request_id, &p.summary_fr);
        e.proposal_id = p.proposal_id.clone();
        e.state = CardState::Pending;
        self.push(e);
    }

    /// Réponse de l'utilisateur à une carte ; renvoie l'identifiant de requête si la carte était en attente.
    pub fn answer(&mut self, proposal_id: &str, approved: bool) -> Option<String> {
        let e = self.entries.iter_mut().find(|e| e.proposal_id == proposal_id && e.state == CardState::Pending)?;
        e.state = if approved { CardState::Approved } else { CardState::Refused };
        self.revision += 1;
        Some(e.request_id.clone())
    }

    /// La réponse n'a pas pu être transmise : la carte expire.
    pub fn expire(&mut self, proposal_id: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.proposal_id == proposal_id) {
            e.state = CardState::Expired;
            self.revision += 1;
        }
    }

    fn finish(&mut self, request_id: &str) {
        for e in self.entries.iter_mut() {
            if e.request_id == request_id && e.state == CardState::Pending {
                e.state = CardState::Expired;
            }
        }
        if self.active.as_deref() == Some(request_id) {
            self.active = None;
        }
        self.revision += 1;
    }

    /// Fin de requête. `final_text` est le texte du dernier tour (déjà reçu en flux en temps
    /// normal) ou un message non diffusé (refus, réponse tronquée, trop d'étapes) : il n'est
    /// ajouté que s'il n'est pas déjà affiché.
    pub fn done(&mut self, request_id: &str, final_text: &str) {
        let fin = final_text.trim();
        if !fin.is_empty() {
            let last_is_ours =
                self.entries.last().is_some_and(|e| e.kind == EntryKind::Assistant && e.request_id == request_id);
            if last_is_ours {
                let last = self.entries.last_mut().expect("dernière entrée");
                let shown = last.text.trim();
                if shown != fin {
                    if fin.starts_with(shown) {
                        // Le texte diffusé est complété (ex. avertissement de réponse tronquée).
                        last.text = clip(fin);
                        self.revision += 1;
                    } else {
                        self.push(Entry::new(EntryKind::Assistant, request_id, fin));
                    }
                }
            } else {
                let shown = self
                    .entries
                    .iter()
                    .any(|e| e.kind == EntryKind::Assistant && e.request_id == request_id && e.text.trim() == fin);
                if !shown {
                    self.push(Entry::new(EntryKind::Assistant, request_id, fin));
                }
            }
        }
        self.finish(request_id);
    }

    pub fn failed(&mut self, request_id: &str, msg: &str) {
        self.push(Entry::new(EntryKind::Error, request_id, msg));
        self.finish(request_id);
    }

    /// Échec sur la limite d'utilisation du forfait ChatGPT (carte dédiée).
    pub fn usage_limit(&mut self, request_id: &str, msg: &str) {
        self.push(Entry::new(EntryKind::UsageLimit, request_id, msg));
        self.finish(request_id);
    }

    pub fn notice(&mut self, text: &str) {
        self.push(Entry::new(EntryKind::Notice, "", text));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.active = None;
        self.revision += 1;
    }
}

// ------------------------------------------------------------------ routage

/// Conversation affichée par le shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Conv {
    Assistant,
    Onboarding,
}

/// Où afficher une proposition d'action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Carte dans la conversation du shell qui a lancé la requête.
    Inline(Conv),
    /// Dialogue de confirmation séparé (demande externe : osmose-mcp, osmose-winrun…).
    Dialog,
    /// Le terminal (`osm ask`) confirme lui-même.
    Ignore,
}

/// Choisit l'interface de confirmation d'une proposition.
pub fn route_proposal(p: &ToolProposal, requests: &HashMap<String, Conv>) -> Route {
    match p.origin {
        ProposalOrigin::Cli => Route::Ignore,
        ProposalOrigin::Shell | ProposalOrigin::External => match requests.get(&p.request_id) {
            Some(c) => Route::Inline(*c),
            None => Route::Dialog,
        },
    }
}

/// Faut-il afficher des données `user_only` pour cette requête ?
/// Oui pour les requêtes du shell et les exécutions externes autonomes (`external-…`) ;
/// non pour les autres (requêtes `osm ask`, qui les affichent dans le terminal).
pub fn show_user_only(request_id: &str, requests: &HashMap<String, Conv>) -> bool {
    requests.contains_key(request_id) || request_id.starts_with("external-")
}

/// Données `user_only` affichables (ex. configuration WireGuard).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Secret {
    pub title: String,
    pub filename: Option<String>,
    pub text: String,
}

/// Nom de fichier sûr pour l'enregistrement (`osmose-laptop.conf`).
pub fn safe_filename(name: &str) -> Option<String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    ok.then(|| name.to_string())
}

/// Interprète une charge `user_only` (JSON). Champs connus : `config` (+ `filename`), sinon le JSON lui-même.
pub fn parse_secret(payload_json: &str) -> Option<Secret> {
    let v: serde_json::Value = serde_json::from_str(payload_json).ok()?;
    let obj = v.as_object()?;
    if let Some(cfg) = obj.get("config").and_then(|c| c.as_str()) {
        return Some(Secret {
            title: "Configuration de connexion (WireGuard)".into(),
            filename: obj.get("filename").and_then(|f| f.as_str()).and_then(safe_filename),
            text: clip(cfg),
        });
    }
    let text = serde_json::to_string_pretty(&v).ok()?;
    Some(Secret { title: "Données confidentielles".into(), filename: None, text: clip(&text) })
}

// ------------------------------------------------------------------ concentrateur d'événements

/// Événement reçu de l'agent (`org.osmose.Assistant1`).
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    Delta { request_id: String, text: String },
    Activity { request_id: String, summary: String },
    Proposal(ToolProposal),
    UserOnly { request_id: String, payload_json: String },
    Done { request_id: String, final_text: String },
    Failed { request_id: String, message: String },
    Link(LinkStatus),
}

impl AgentEvent {
    fn request_id(&self) -> Option<&str> {
        match self {
            Self::Delta { request_id, .. }
            | Self::Activity { request_id, .. }
            | Self::UserOnly { request_id, .. }
            | Self::Done { request_id, .. }
            | Self::Failed { request_id, .. } => Some(request_id),
            Self::Proposal(p) => Some(&p.request_id),
            Self::Link(_) => None,
        }
    }
}

/// Conséquence à appliquer par l'interface.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// La conversation a changé (rafraîchir son affichage).
    Refresh(Conv),
    /// Montrer la fenêtre de la conversation (une carte attend une réponse).
    Reveal(Conv),
    /// La porte d'accès a changé.
    Gate,
    /// La file des dialogues de confirmation a changé.
    Dialogs,
    /// Données confidentielles à montrer.
    Secret(Secret),
    /// L'état du forfait ChatGPT (bandeau près de la saisie) a changé.
    Plan,
}

/// Nombre maximal d'événements mis en attente pendant un `Ask` sans réponse.
pub const MAX_ORPHANS: usize = 2000;
/// Au-delà, les requêtes terminées et disparues de l'affichage sont oubliées.
pub const MAX_TRACKED_REQUESTS: usize = 256;

/// État complet de l'interface (sans Slint).
#[derive(Debug, Default)]
pub struct Hub {
    pub gate: Gate,
    pub assistant: Conversation,
    pub onboarding: Conversation,
    requests: HashMap<String, Conv>,
    /// Conversations dont l'`Ask` est parti sans identifiant de requête connu.
    awaiting: Vec<Conv>,
    /// Événements de requêtes inconnues reçus pendant ce temps.
    orphans: std::collections::VecDeque<AgentEvent>,
    /// Propositions à confirmer dans un dialogue séparé.
    pub dialogs: std::collections::VecDeque<ToolProposal>,
    /// Dernière requête du shell arrêtée par la limite d'utilisation du forfait ChatGPT
    /// (levé par la réussite suivante ou un changement de compte).
    pub usage_limited: bool,
    /// Fenêtre « Vous utilisez votre forfait ChatGPT ».
    pub plan_intro: PlanIntro,
}

impl Hub {
    pub fn conversation(&self, c: Conv) -> &Conversation {
        match c {
            Conv::Assistant => &self.assistant,
            Conv::Onboarding => &self.onboarding,
        }
    }

    pub fn conversation_mut(&mut self, c: Conv) -> &mut Conversation {
        match c {
            Conv::Assistant => &mut self.assistant,
            Conv::Onboarding => &mut self.onboarding,
        }
    }

    /// Bandeau du forfait ChatGPT près de la zone de saisie.
    pub fn plan_strip(&self) -> PlanStrip {
        if self.gate.active_provider() != Some(ProviderKind::Chatgpt) {
            PlanStrip::Hidden
        } else if self.usage_limited {
            PlanStrip::Limited
        } else {
            PlanStrip::InUse
        }
    }

    pub fn conversation_id(c: Conv) -> &'static str {
        match c {
            Conv::Assistant => ASSISTANT_CONVERSATION,
            Conv::Onboarding => ONBOARDING_CONVERSATION,
        }
    }

    /// L'utilisateur envoie un message ; `true` si l'`Ask` doit partir.
    pub fn send(&mut self, c: Conv, text: &str) -> bool {
        if self.awaiting.contains(&c) {
            return false;
        }
        let ok = self.conversation_mut(c).user_message(text);
        if ok {
            self.awaiting.push(c);
        }
        ok
    }

    /// `Ask` a répondu : la requête est rattachée à la conversation, les événements reçus
    /// entre-temps sont rejoués.
    pub fn started(&mut self, c: Conv, request_id: &str) -> Vec<Effect> {
        self.awaiting.retain(|x| *x != c);
        if self.requests.len() >= MAX_TRACKED_REQUESTS {
            // Oublie les requêtes dont plus rien n'est affiché.
            let (a, o) = (&self.assistant, &self.onboarding);
            self.requests.retain(|rid, conv| match conv {
                Conv::Assistant => a.owns(rid),
                Conv::Onboarding => o.owns(rid),
            });
        }
        self.requests.insert(request_id.to_string(), c);
        self.conversation_mut(c).started(request_id);
        let mut effects = vec![Effect::Refresh(c)];
        effects.extend(self.replay());
        effects
    }

    /// `Ask` a échoué.
    pub fn start_failed(&mut self, c: Conv, msg: &str) -> Vec<Effect> {
        self.awaiting.retain(|x| *x != c);
        self.conversation_mut(c).start_failed(msg);
        let mut effects = vec![Effect::Refresh(c)];
        effects.extend(self.replay());
        effects
    }

    fn replay(&mut self) -> Vec<Effect> {
        if !self.awaiting.is_empty() {
            return Vec::new();
        }
        let pending: Vec<AgentEvent> = self.orphans.drain(..).collect();
        pending.into_iter().flat_map(|e| self.on_event(e)).collect()
    }

    /// Conversation qui a lancé `request_id`, si c'est le shell.
    pub fn owner(&self, request_id: &str) -> Option<Conv> {
        self.requests.get(request_id).copied()
    }

    /// Applique un événement de l'agent.
    pub fn on_event(&mut self, ev: AgentEvent) -> Vec<Effect> {
        if let AgentEvent::Link(l) = ev {
            self.gate.on_link(l);
            let mut fx = vec![Effect::Gate];
            if self.usage_limited && self.gate.active_provider() != Some(ProviderKind::Chatgpt) {
                self.usage_limited = false;
                fx.push(Effect::Plan);
            }
            return fx;
        }
        let rid = ev.request_id().unwrap_or_default().to_string();
        let owner = self.owner(&rid);
        if owner.is_none() && !self.awaiting.is_empty() {
            // Peut-être la réponse à un `Ask` dont l'identifiant n'est pas encore arrivé.
            if self.orphans.len() >= MAX_ORPHANS {
                self.orphans.pop_front();
            }
            self.orphans.push_back(ev);
            return Vec::new();
        }
        match ev {
            AgentEvent::Proposal(p) => match route_proposal(&p, &self.requests) {
                Route::Inline(c) if self.can_show_inline(c) => {
                    self.conversation_mut(c).proposal(&p);
                    vec![Effect::Refresh(c), Effect::Reveal(c)]
                }
                // Conversation hors de l'écran (accueil terminé ou quitté, porte affichée par-dessus
                // l'assistant) : une carte serait invisible, le dialogue séparé la remplace.
                Route::Inline(_) | Route::Dialog => {
                    if self.dialogs.iter().any(|d| d.proposal_id == p.proposal_id) || self.dialogs.len() >= 16 {
                        return Vec::new();
                    }
                    self.dialogs.push_back(p);
                    vec![Effect::Dialogs]
                }
                Route::Ignore => Vec::new(),
            },
            AgentEvent::UserOnly { request_id, payload_json } => {
                if !show_user_only(&request_id, &self.requests) {
                    return Vec::new();
                }
                match parse_secret(&payload_json) {
                    Some(s) => vec![Effect::Secret(s)],
                    None => Vec::new(),
                }
            }
            AgentEvent::Delta { request_id, text } => match owner {
                Some(c) => {
                    self.conversation_mut(c).delta(&request_id, &text);
                    vec![Effect::Refresh(c)]
                }
                None => Vec::new(),
            },
            AgentEvent::Activity { request_id, summary } => match owner {
                Some(c) => {
                    self.conversation_mut(c).activity(&request_id, &summary);
                    vec![Effect::Refresh(c)]
                }
                None => Vec::new(),
            },
            AgentEvent::Done { request_id, final_text } => {
                let mut fx = self.drop_dialogs_of(&request_id);
                if let Some(c) = owner {
                    self.conversation_mut(c).done(&request_id, &final_text);
                    fx.push(Effect::Refresh(c));
                    // Une requête a abouti : la limite ne s'applique plus.
                    if self.usage_limited {
                        self.usage_limited = false;
                        fx.push(Effect::Plan);
                    }
                }
                fx
            }
            AgentEvent::Failed { request_id, message } => {
                let mut fx = self.drop_dialogs_of(&request_id);
                if let Some(c) = owner {
                    if is_chatgpt_usage_limit(&message, self.gate.active_provider()) {
                        self.conversation_mut(c).usage_limit(&request_id, &message);
                        self.usage_limited = true;
                        fx.push(Effect::Plan);
                    } else {
                        self.conversation_mut(c).failed(&request_id, &message);
                    }
                    fx.push(Effect::Refresh(c));
                }
                fx
            }
            AgentEvent::Link(_) => unreachable!(),
        }
    }

    /// Une carte de la conversation `c` peut-elle être vue (ou sa fenêtre ouverte) ?
    /// L'accueil n'existe que dans la porte, à l'étape d'accueil ; la fenêtre de l'assistant
    /// ne s'ouvre pas sous la porte plein écran.
    pub fn can_show_inline(&self, c: Conv) -> bool {
        match c {
            Conv::Onboarding => self.gate.onboarding_shown(),
            Conv::Assistant => !self.gate.visible(),
        }
    }

    /// Une requête terminée n'attend plus de confirmation.
    fn drop_dialogs_of(&mut self, request_id: &str) -> Vec<Effect> {
        let before = self.dialogs.len();
        // Le dialogue affiché (en tête) est retiré aussi : la réponse serait refusée.
        self.dialogs.retain(|d| d.request_id != request_id);
        if self.dialogs.len() != before { vec![Effect::Dialogs] } else { Vec::new() }
    }

    /// Réponse au dialogue en tête de file ; renvoie la proposition à confirmer.
    pub fn answer_dialog(&mut self) -> Option<ToolProposal> {
        self.dialogs.pop_front()
    }

    /// Une requête est-elle en cours (ou en train de partir) dans cette conversation ?
    pub fn is_busy(&self, c: Conv) -> bool {
        self.awaiting.contains(&c) || self.conversation(c).busy()
    }

    /// L'agent a quitté le bus : les requêtes en cours n'aboutiront pas.
    pub fn agent_lost(&mut self, msg: &str) -> Vec<Effect> {
        let mut fx = Vec::new();
        for c in [Conv::Assistant, Conv::Onboarding] {
            if let Some(rid) = self.conversation(c).active.clone() {
                self.conversation_mut(c).failed(&rid, msg);
                fx.push(Effect::Refresh(c));
            }
        }
        self.orphans.clear();
        // Les requêtes de l'instance arrêtée n'émettront plus rien.
        self.requests.clear();
        if !self.dialogs.is_empty() {
            self.dialogs.clear();
            fx.push(Effect::Dialogs);
        }
        fx
    }

    /// Nouvelle conversation de l'assistant.
    pub fn reset(&mut self, c: Conv) {
        self.requests.retain(|_, v| *v != c);
        self.awaiting.retain(|x| *x != c);
        self.conversation_mut(c).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn linked(p: ProviderKind) -> LinkStatus {
        LinkStatus { linked: true, provider: Some(p), account_label: Some("o***@example.org".into()), detail: None }
    }

    fn profile(onboarded: bool) -> Profile {
        Profile { onboarded, ..Profile::default() }
    }

    #[test]
    fn done_text_is_shown_once() {
        // Texte diffusé puis identique en fin : pas de doublon.
        let mut c = Conversation::default();
        c.user_message("x");
        c.started("r1");
        c.delta("r1", "Bonjour");
        c.done("r1", "Bonjour");
        assert_eq!(c.entries.iter().filter(|e| e.kind == EntryKind::Assistant).count(), 1);
        // Réponse tronquée : le texte diffusé est complété.
        c.user_message("y");
        c.started("r2");
        c.delta("r2", "Début");
        c.done("r2", "Début\n\n(réponse tronquée)");
        assert_eq!(c.entries.last().unwrap().text, "Début\n\n(réponse tronquée)");
        // Texte après une action, non diffusé (refus) : ajouté.
        c.user_message("z");
        c.started("r3");
        c.delta("r3", "Je vais vérifier.");
        c.activity("r3", "Lecture du journal");
        c.done("r3", "Je ne peux pas aider pour cela.");
        assert_eq!(c.entries.last().unwrap().text, "Je ne peux pas aider pour cela.");
        // Déjà affiché plus haut (avant une activité) : pas de doublon.
        c.user_message("w");
        c.started("r4");
        c.delta("r4", "Voilà.");
        c.activity("r4", "Terminé");
        c.done("r4", "Voilà.");
        assert_eq!(c.entries.last().unwrap().kind, EntryKind::Activity);
    }

    #[test]
    fn account_line_uses_short_names() {
        assert_eq!(account_line(None), "");
        assert_eq!(account_line(Some(&LinkStatus::default())), "");
        let mut l = linked(ProviderKind::Chatgpt);
        l.account_label = None;
        assert_eq!(account_line(Some(&l)), "ChatGPT");
        l.account_label = Some("c***@example.com".into());
        assert_eq!(account_line(Some(&l)), "ChatGPT · c***@example.com");
        for p in ProviderKind::ALL {
            assert!(!short_name_fr(p).is_empty());
        }
    }

    #[test]
    fn providers_order_and_labels() {
        let order = providers_in_order();
        assert_eq!(order[0], ProviderKind::Chatgpt);
        assert_eq!(order[0].label_fr(), "Continuer avec ChatGPT");
        assert_eq!(order.len(), 5);
        for p in order {
            assert!(!billing_fr(p).is_empty());
            assert!(!billing_fr(p).contains("Claude Code"), "règles de marque");
        }
    }

    #[test]
    fn gate_full_flow_chatgpt() {
        let mut g = Gate::default();
        g.on_link(LinkStatus::default());
        g.on_profile(profile(false));
        assert_eq!(g.step, GateStep::Choose);
        assert!(g.required() && !g.dismissable());
        assert!(!g.close(), "impossible de fermer sans compte lié");

        g.choose(ProviderKind::Chatgpt);
        assert!(matches!(g.step, GateStep::Login { busy: true, .. }));
        let ch = LoginChallenge {
            provider: Some(ProviderKind::Chatgpt),
            authorize_url: Some("https://auth.openai.com/api/accounts/authorize?x=1".into()),
            callback_port: Some(1455),
            accepts_callback_paste: true,
            terminal_command: None,
            instructions_fr: "Ouvrez le lien.".into(),
        };
        assert!(g.on_challenge(1, ch.clone()));
        assert_eq!(login_mode(ProviderKind::Chatgpt, Some(&ch)), LoginMode::Browser);
        assert!(matches!(&g.step, GateStep::Login { busy: false, challenge: Some(_), .. }));

        // Un statut « non lié » ne fait pas quitter l'écran de connexion.
        g.on_link(LinkStatus::default());
        assert!(matches!(g.step, GateStep::Login { .. }));

        g.on_login_error("URL invalide".into());
        assert_eq!(g.error.as_deref(), Some("URL invalide"));

        // Connexion terminée (signal link_changed) → accueil.
        g.on_link(linked(ProviderKind::Chatgpt));
        assert_eq!(g.step, GateStep::Onboarding);
        assert!(g.error.is_none());
        assert!(!g.close(), "l'accueil n'est pas terminé");

        g.on_onboarded();
        assert_eq!(g.step, GateStep::Hidden);
        assert!(!g.required());
    }

    fn challenge(p: ProviderKind) -> LoginChallenge {
        match p {
            ProviderKind::Chatgpt => LoginChallenge {
                provider: Some(p),
                authorize_url: Some("https://auth.openai.com/api/accounts/authorize?x=1".into()),
                callback_port: Some(1455),
                accepts_callback_paste: true,
                ..LoginChallenge::default()
            },
            _ => LoginChallenge {
                provider: Some(p),
                terminal_command: Some(vec!["claude".into(), "auth".into(), "login".into()]),
                ..LoginChallenge::default()
            },
        }
    }

    #[test]
    fn late_or_foreign_challenges_are_ignored() {
        let mut g = Gate::default();
        g.on_link(LinkStatus::default());
        g.on_profile(profile(false));
        // Claude choisi, puis retour, puis ChatGPT : les deux StartLogin sont en vol.
        let s_claude = g.choose(ProviderKind::ClaudeSubscription);
        g.back();
        let s_gpt = g.choose(ProviderKind::Chatgpt);
        assert_ne!(s_claude, s_gpt);
        assert_eq!(g.login_seq(), s_gpt);
        // La réponse de Claude arrive en retard : ni écran terminal, ni terminal.
        assert!(!g.on_challenge(s_claude, challenge(ProviderKind::ClaudeSubscription)));
        assert!(matches!(&g.step, GateStep::Login { provider: ProviderKind::Chatgpt, challenge: None, busy: true }));
        // Défi d'un autre fournisseur avec le bon numéro : refusé aussi.
        assert!(!g.on_challenge(s_gpt, challenge(ProviderKind::ClaudeConsole)));
        // Son échec tardif n'affiche rien.
        assert!(!g.on_login_reply_error(s_claude, "Claude Code absent".into()));
        assert!(g.error.is_none());
        // La bonne réponse est acceptée ; un défi sans fournisseur aussi (ancien agent).
        assert!(g.on_challenge(s_gpt, challenge(ProviderKind::Chatgpt)));
        assert_eq!(login_mode(ProviderKind::Chatgpt, g.step_challenge()), LoginMode::Browser);
        assert!(g.on_challenge(s_gpt, LoginChallenge { provider: None, ..challenge(ProviderKind::Chatgpt) }));
        assert!(g.on_login_reply_error(s_gpt, "URL invalide".into()));
        assert_eq!(g.error.as_deref(), Some("URL invalide"));
        // Après un retour au choix, plus rien de cette tentative n'est appliqué.
        g.back();
        assert!(!g.on_challenge(s_gpt, challenge(ProviderKind::Chatgpt)));
        assert!(!g.on_login_reply_error(s_gpt, "x".into()));
        assert_eq!(g.step, GateStep::Choose);
        assert!(g.error.is_none());
    }

    #[test]
    fn gate_hidden_when_ready_and_reopens_when_link_lost() {
        let mut g = Gate::default();
        g.on_profile(profile(true));
        g.on_link(linked(ProviderKind::AnthropicApiKey));
        assert_eq!(g.step, GateStep::Hidden);
        // Session expirée : la porte revient.
        g.on_link(LinkStatus { detail: Some("Session expirée".into()), ..LinkStatus::default() });
        assert_eq!(g.step, GateStep::Choose);
        assert!(!g.dismissable());
    }

    #[test]
    fn gate_forced_can_be_closed_when_linked() {
        let mut g = Gate::default();
        g.on_profile(profile(true));
        g.on_link(linked(ProviderKind::Chatgpt));
        g.force_show();
        assert_eq!(g.step, GateStep::Choose);
        // Un nouveau statut lié ne referme pas une porte ouverte explicitement.
        g.on_link(linked(ProviderKind::Chatgpt));
        assert_eq!(g.step, GateStep::Choose);
        g.go_onboarding();
        assert_eq!(g.step, GateStep::Onboarding);
        g.back();
        assert_eq!(g.step, GateStep::Choose);
        assert!(g.close());
        assert_eq!(g.step, GateStep::Hidden);
        assert!(!g.forced);
    }

    #[test]
    fn gate_back_and_unreachable_agent() {
        let mut g = Gate::default();
        g.on_link(LinkStatus::default());
        g.on_profile(profile(false));
        g.choose(ProviderKind::OpenaiApiKey);
        assert_eq!(login_mode(ProviderKind::OpenaiApiKey, None), LoginMode::ApiKey);
        g.back();
        assert_eq!(g.step, GateStep::Choose);
        g.on_agent_unreachable("Agent injoignable".into());
        assert_eq!(g.step, GateStep::Choose);
        assert!(g.required());

        // Démarrage sans agent : état inconnu, la porte s'affiche et ne se ferme pas.
        let mut g = Gate::default();
        g.on_agent_unreachable("Agent injoignable".into());
        assert_eq!(g.step, GateStep::Choose);
        assert!(g.required() && !g.close());
        assert_eq!(g.error.as_deref(), Some("Agent injoignable"));
        // L'agent revient : compte lié et accueil terminé, la porte disparaît.
        g.on_link(linked(ProviderKind::Chatgpt));
        g.on_profile(profile(true));
        assert_eq!(g.step, GateStep::Hidden);

        // Agent arrêté en cours de session : le bureau reste utilisable (pas de porte).
        g.on_agent_unreachable("Agent injoignable".into());
        assert_eq!(g.step, GateStep::Hidden);
        assert!(!g.required());

        // Accueil en cours et agent perdu : retour au choix, avec le message.
        let mut g = Gate::default();
        g.on_link(linked(ProviderKind::Chatgpt));
        g.on_profile(profile(false));
        assert_eq!(g.step, GateStep::Onboarding);
        g.on_agent_unreachable("Agent injoignable".into());
        assert_eq!(g.step, GateStep::Choose);
    }

    #[test]
    fn login_modes() {
        let term = LoginChallenge {
            terminal_command: Some(vec!["claude".into(), "auth".into(), "login".into()]),
            ..LoginChallenge::default()
        };
        assert_eq!(login_mode(ProviderKind::ClaudeSubscription, Some(&term)), LoginMode::Terminal);
        assert_eq!(login_mode(ProviderKind::ClaudeConsole, None), LoginMode::Terminal);
        assert_eq!(login_mode(ProviderKind::Chatgpt, None), LoginMode::Browser);
        assert_eq!(login_mode(ProviderKind::AnthropicApiKey, Some(&LoginChallenge::default())), LoginMode::ApiKey);
    }

    #[test]
    fn ssh_tip_mentions_port_and_sanitizes_user() {
        let t = ssh_tip(1460, "alice;rm -rf");
        assert!(t.contains("ssh -L 1460:127.0.0.1:1460 alicerm-rf@<adresse-du-serveur>"), "{t}");
        assert!(ssh_tip(1455, "").contains("utilisateur@"));
    }

    fn proposal(rid: &str, pid: &str, origin: ProposalOrigin) -> ToolProposal {
        ToolProposal {
            request_id: rid.into(),
            proposal_id: pid.into(),
            origin,
            tool: "install_packages".into(),
            invocation: json!({"broker": {"action": "packages_install", "packages": ["gimp"]}}),
            summary_fr: "Installer : gimp".into(),
        }
    }

    #[test]
    fn routing_by_origin() {
        let mut reqs = HashMap::new();
        reqs.insert("r-assist".to_string(), Conv::Assistant);
        reqs.insert("r-onb".to_string(), Conv::Onboarding);
        assert_eq!(
            route_proposal(&proposal("r-assist", "p", ProposalOrigin::Shell), &reqs),
            Route::Inline(Conv::Assistant)
        );
        assert_eq!(
            route_proposal(&proposal("r-onb", "p", ProposalOrigin::Shell), &reqs),
            Route::Inline(Conv::Onboarding)
        );
        // Claude Code (osmose-mcp) pendant une requête du shell : carte dans la conversation.
        assert_eq!(
            route_proposal(&proposal("r-assist", "p", ProposalOrigin::External), &reqs),
            Route::Inline(Conv::Assistant)
        );
        // Demande externe autonome (osmose-winrun, osmose-mcp) : dialogue.
        assert_eq!(route_proposal(&proposal("external-1", "p", ProposalOrigin::External), &reqs), Route::Dialog);
        // Diagnostic lancé par osmose-winrun (client « shell », requête inconnue) : dialogue.
        assert_eq!(route_proposal(&proposal("r-winrun", "p", ProposalOrigin::Shell), &reqs), Route::Dialog);
        // Le terminal confirme lui-même.
        assert_eq!(route_proposal(&proposal("r-assist", "p", ProposalOrigin::Cli), &reqs), Route::Ignore);
        assert_eq!(route_proposal(&proposal("r-cli", "p", ProposalOrigin::Cli), &reqs), Route::Ignore);

        assert!(show_user_only("r-assist", &reqs));
        assert!(show_user_only("external-42", &reqs));
        assert!(!show_user_only("r-cli", &reqs));
    }

    #[test]
    fn conversation_streaming_cards_and_completion() {
        let mut c = Conversation::default();
        assert!(!c.user_message("   "));
        assert!(c.user_message("Installe GIMP"));
        c.started("r1");
        assert!(!c.user_message("encore"), "une requête à la fois");
        c.delta("r1", "Je ");
        c.delta("r1", "propose…");
        c.activity("r1", "Recherche dans le catalogue");
        c.proposal(&proposal("r1", "p1", ProposalOrigin::Shell));
        c.proposal(&proposal("r1", "p1", ProposalOrigin::Shell)); // doublon ignoré
        c.proposal(&proposal("r1", "p2", ProposalOrigin::Shell));
        assert_eq!(c.answer("p1", true), Some("r1".to_string()));
        assert_eq!(c.answer("p1", false), None, "déjà répondu");
        c.delta("r1", "C'est fait.");
        // `final_text` = texte du dernier tour, déjà diffusé.
        c.done("r1", "C'est fait.");
        let kinds: Vec<_> = c.entries.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                EntryKind::User,
                EntryKind::Assistant,
                EntryKind::Activity,
                EntryKind::Proposal,
                EntryKind::Proposal,
                EntryKind::Assistant
            ]
        );
        assert_eq!(c.entries[1].text, "Je propose…");
        assert_eq!(c.entries[3].state, CardState::Approved);
        assert_eq!(c.entries[4].state, CardState::Expired, "carte sans réponse expirée à la fin");
        assert!(!c.busy());
        assert!(c.owns("r1"));
    }

    #[test]
    fn conversation_done_without_deltas_and_failure() {
        let mut c = Conversation::default();
        c.user_message("Bonjour");
        c.started("r2");
        c.done("r2", "Bonjour !");
        assert_eq!(c.entries.last().unwrap().text, "Bonjour !");
        c.user_message("Et ensuite ?");
        c.started("r3");
        c.failed("r3", "Limite d'usage atteinte");
        assert_eq!(c.entries.last().unwrap().kind, EntryKind::Error);
        assert!(!c.busy());
        c.user_message("x");
        c.start_failed("Agent injoignable");
        assert!(!c.busy());
    }

    #[test]
    fn conversation_is_bounded() {
        let mut c = Conversation::default();
        for i in 0..(MAX_ENTRIES + 50) {
            c.notice(&format!("n{i}"));
        }
        assert_eq!(c.entries.len(), MAX_ENTRIES);
        assert_eq!(c.entries[0].text, "n50");
        let big = "é".repeat(MAX_TEXT);
        c.delta("r", &big);
        assert!(c.entries.last().unwrap().text.len() <= MAX_TEXT + 3);
    }

    #[test]
    fn secrets() {
        let s = parse_secret(
            &json!({"filename": "osmose-laptop.conf", "config": "[Interface]\nPrivateKey = X", "qr_utf8": "▀"})
                .to_string(),
        )
        .unwrap();
        assert_eq!(s.filename.as_deref(), Some("osmose-laptop.conf"));
        assert!(s.text.starts_with("[Interface]"));
        let s = parse_secret(&json!({"filename": "../../.bashrc", "config": "x"}).to_string()).unwrap();
        assert_eq!(s.filename, None, "nom de fichier dangereux refusé");
        let s = parse_secret(&json!({"token": "abc"}).to_string()).unwrap();
        assert!(s.text.contains("abc") && s.filename.is_none());
        assert!(parse_secret("not json").is_none());
        assert!(parse_secret("[1,2]").is_none());
        assert_eq!(safe_filename(".hidden"), None);
        assert_eq!(safe_filename("a b.conf"), None);
    }

    fn hub_ready() -> Hub {
        let mut h = Hub::default();
        h.gate.on_profile(profile(true));
        h.gate.on_link(linked(ProviderKind::Chatgpt));
        h
    }

    #[test]
    fn hub_routes_shell_requests_inline_and_unknown_to_dialogs() {
        let mut h = hub_ready();
        assert!(h.send(Conv::Assistant, "Installe GIMP"));
        assert!(!h.send(Conv::Assistant, "encore"), "Ask déjà en cours");
        // Un delta arrive avant la réponse d'Ask : il est mis de côté…
        assert!(h.on_event(AgentEvent::Delta { request_id: "r1".into(), text: "Je ".into() }).is_empty());
        // … puis rejoué quand l'identifiant est connu.
        let fx = h.started(Conv::Assistant, "r1");
        assert!(fx.contains(&Effect::Refresh(Conv::Assistant)));
        assert_eq!(h.assistant.entries.last().unwrap().text, "Je ");

        let fx = h.on_event(AgentEvent::Proposal(proposal("r1", "p1", ProposalOrigin::Shell)));
        assert_eq!(fx, vec![Effect::Refresh(Conv::Assistant), Effect::Reveal(Conv::Assistant)]);
        assert_eq!(h.assistant.entries.last().unwrap().state, CardState::Pending);
        assert!(h.assistant.waiting_for_user());

        // Diagnostic d'osmose-winrun (requête inconnue, client shell) : dialogue.
        let fx = h.on_event(AgentEvent::Proposal(proposal("r-wine", "p9", ProposalOrigin::Shell)));
        assert_eq!(fx, vec![Effect::Dialogs]);
        // Proposition du terminal : ignorée.
        assert!(h.on_event(AgentEvent::Proposal(proposal("r-cli", "p8", ProposalOrigin::Cli))).is_empty());
        // Texte d'une requête inconnue (osm ask) : ignoré.
        assert!(h.on_event(AgentEvent::Delta { request_id: "r-cli".into(), text: "x".into() }).is_empty());
        // La requête du diagnostic se termine : son dialogue disparaît.
        let fx = h.on_event(AgentEvent::Done { request_id: "r-wine".into(), final_text: "fini".into() });
        assert_eq!(fx, vec![Effect::Dialogs]);
        assert!(h.dialogs.is_empty());

        let fx = h.on_event(AgentEvent::Done { request_id: "r1".into(), final_text: "Je propose".into() });
        assert_eq!(fx, vec![Effect::Refresh(Conv::Assistant)]);
        assert!(!h.assistant.busy());
    }

    #[test]
    fn hub_orphans_unclaimed_after_ask_go_to_dialogs() {
        let mut h = hub_ready();
        h.send(Conv::Onboarding, "Bonjour");
        // Proposition externe autonome pendant l'attente : différée.
        assert!(h.on_event(AgentEvent::Proposal(proposal("external-7", "px", ProposalOrigin::External))).is_empty());
        let fx = h.started(Conv::Onboarding, "r-onb");
        assert!(fx.contains(&Effect::Dialogs), "{fx:?}");
        assert_eq!(h.dialogs.len(), 1);
        assert_eq!(h.answer_dialog().unwrap().proposal_id, "px");
        assert!(h.answer_dialog().is_none());
        // Échec d'Ask : rien ne reste en attente.
        h.send(Conv::Assistant, "x");
        h.on_event(AgentEvent::Delta { request_id: "zz".into(), text: "y".into() });
        h.start_failed(Conv::Assistant, "Agent injoignable");
        assert_eq!(h.assistant.entries.last().unwrap().kind, EntryKind::Error);
        assert!(h.send(Conv::Assistant, "à nouveau"));
    }

    #[test]
    fn hub_user_only_and_link_events() {
        let mut h = hub_ready();
        h.send(Conv::Assistant, "Ajoute mon portable");
        h.started(Conv::Assistant, "r5");
        let payload = json!({"filename": "osmose-laptop.conf", "config": "[Interface]"}).to_string();
        let fx = h.on_event(AgentEvent::UserOnly { request_id: "r5".into(), payload_json: payload.clone() });
        assert!(matches!(&fx[0], Effect::Secret(s) if s.filename.as_deref() == Some("osmose-laptop.conf")));
        // Données d'une requête du terminal : affichées par le terminal, pas ici.
        assert!(h.on_event(AgentEvent::UserOnly { request_id: "r-cli".into(), payload_json: payload }).is_empty());
        // Perte de la liaison : la porte revient.
        let fx = h.on_event(AgentEvent::Link(LinkStatus::default()));
        assert_eq!(fx, vec![Effect::Gate]);
        assert_eq!(h.gate.step, GateStep::Choose);
        h.reset(Conv::Assistant);
        assert!(h.assistant.entries.is_empty());
        assert!(h.owner("r5").is_none());
    }

    #[test]
    fn proposals_of_conversations_off_screen_go_to_dialogs() {
        // Accueil en cours dans la porte : carte dans la conversation.
        let mut h = Hub::default();
        h.gate.on_link(linked(ProviderKind::Chatgpt));
        h.gate.on_profile(profile(false));
        assert!(h.gate.onboarding_shown());
        h.send(Conv::Onboarding, "Bonjour");
        h.started(Conv::Onboarding, "r-onb");
        let fx = h.on_event(AgentEvent::Proposal(proposal("r-onb", "p1", ProposalOrigin::Shell)));
        assert_eq!(fx, vec![Effect::Refresh(Conv::Onboarding), Effect::Reveal(Conv::Onboarding)]);
        assert!(h.dialogs.is_empty());
        // « Terminer » enregistré alors que la requête tourne encore : la porte disparaît, la
        // proposition suivante de cette requête passe par un dialogue visible.
        h.gate.on_onboarded();
        assert!(!h.gate.visible());
        let fx = h.on_event(AgentEvent::Proposal(proposal("r-onb", "p2", ProposalOrigin::Shell)));
        assert_eq!(fx, vec![Effect::Dialogs]);
        assert_eq!(h.dialogs.front().unwrap().proposal_id, "p2");
        // Fin de la requête : le dialogue disparaît.
        assert_eq!(
            h.on_event(AgentEvent::Done { request_id: "r-onb".into(), final_text: String::new() }),
            vec![Effect::Dialogs, Effect::Refresh(Conv::Onboarding)]
        );
        assert!(h.dialogs.is_empty());

        // Porte ouverte (ShowGate) par-dessus une requête de l'assistant : dialogue aussi.
        let mut h = hub_ready();
        h.send(Conv::Assistant, "Installe GIMP");
        h.started(Conv::Assistant, "r-a");
        h.gate.force_show();
        let fx = h.on_event(AgentEvent::Proposal(proposal("r-a", "p3", ProposalOrigin::Shell)));
        assert_eq!(fx, vec![Effect::Dialogs]);
        assert!(!h.assistant.waiting_for_user());
        // Porte refermée : retour aux cartes dans la conversation.
        assert!(h.gate.close());
        let fx = h.on_event(AgentEvent::Proposal(proposal("r-a", "p4", ProposalOrigin::Shell)));
        assert_eq!(fx, vec![Effect::Refresh(Conv::Assistant), Effect::Reveal(Conv::Assistant)]);
        // Accueil quitté par « ← » vers le choix du compte : l'accueil n'est plus à l'écran.
        let mut g = Gate::default();
        g.on_link(linked(ProviderKind::Chatgpt));
        g.on_profile(profile(false));
        g.back();
        assert!(g.visible() && !g.onboarding_shown());
    }

    #[test]
    fn hub_agent_lost_fails_running_requests() {
        let mut h = hub_ready();
        h.send(Conv::Assistant, "Bonjour");
        assert!(h.is_busy(Conv::Assistant));
        h.started(Conv::Assistant, "r1");
        h.on_event(AgentEvent::Proposal(proposal("r-ext", "p2", ProposalOrigin::External)));
        let fx = h.agent_lost("L'agent Osmose s'est arrêté.");
        assert!(fx.contains(&Effect::Refresh(Conv::Assistant)) && fx.contains(&Effect::Dialogs));
        assert!(!h.is_busy(Conv::Assistant));
        assert_eq!(h.assistant.entries.last().unwrap().kind, EntryKind::Error);
        assert!(h.dialogs.is_empty());
        assert!(h.owner("r1").is_none(), "les identifiants de l'ancienne instance sont oubliés");
    }

    #[test]
    fn usage_limit_messages_are_recognized() {
        let gpt = "Limite d'usage atteinte : la limite d'utilisation de votre forfait ChatGPT pour Osmose est \
                   atteinte. Consultez https://chatgpt.com/settings/usage pour voir votre utilisation et gérer l'accès.";
        assert!(is_usage_limit(gpt));
        assert!(is_usage_limit("  ⚠ Limite d’utilisation atteinte"));
        assert!(is_usage_limit("LIMITE D'USAGE ATTEINTE : trop de requêtes (429)"));
        assert!(is_usage_limit("forfait ChatGPT : subscription_sharing_usage_limit_exceeded"));
        assert!(!is_usage_limit("Session expirée : reconnectez-vous (x)."));
        assert!(!is_usage_limit("Réseau : la limite d'usage atteinte n'est pas en cause"));
        assert!(!is_usage_limit(""));
        // Avec ChatGPT : carte dédiée ; clé API ou Claude : erreur ordinaire.
        assert!(is_chatgpt_usage_limit(gpt, Some(ProviderKind::Chatgpt)));
        assert!(is_chatgpt_usage_limit(
            "Limite d'usage atteinte : trop de requêtes (429)",
            Some(ProviderKind::Chatgpt)
        ));
        assert!(is_chatgpt_usage_limit(gpt, None), "le message renvoie aux réglages ChatGPT");
        let api = "Limite d'usage atteinte : crédit API OpenAI épuisé ; vérifiez la facturation de votre compte.";
        assert!(!is_chatgpt_usage_limit(api, Some(ProviderKind::OpenaiApiKey)));
        let claude = "Limite d'usage atteinte : limite d'utilisation atteinte";
        assert!(!is_chatgpt_usage_limit(claude, Some(ProviderKind::ClaudeSubscription)));
        assert!(!is_chatgpt_usage_limit("Réseau : délai dépassé", Some(ProviderKind::Chatgpt)));
    }

    /// Couplage avec osmose-ai : texte réel d'`AiError::UsageLimit` (affiché tel quel par
    /// osmosed dans `Failed`) pour les erreurs de limite du forfait ChatGPT.
    #[test]
    fn usage_limit_prefix_from_contract_is_detected() {
        let msg = format!("{}forfait épuisé", osmose_proto::assistant::USAGE_LIMIT_PREFIX);
        assert!(is_usage_limit(&msg));
        assert!(is_chatgpt_usage_limit(&msg, Some(ProviderKind::Chatgpt)));
        assert!(!is_chatgpt_usage_limit(&msg, Some(ProviderKind::AnthropicApiKey)));
    }

    #[test]
    fn usage_limit_coupling_with_osmose_ai() {
        use osmose_ai::AiError;
        use osmose_ai::responses::{USAGE_URL, map_error_code, map_http_error};
        assert_eq!(USAGE_URL, CHATGPT_USAGE_URL);
        let structured = map_error_code(Some("subscription_sharing_usage_limit_exceeded"), None, None, Some(429));
        assert!(matches!(structured, AiError::UsageLimit(_)));
        let too_many = map_http_error(429, "{}");
        for e in [structured, too_many, AiError::UsageLimit("x".into())] {
            let text = e.to_string();
            assert!(is_usage_limit(&text), "{text}");
            assert!(is_chatgpt_usage_limit(&text, Some(ProviderKind::Chatgpt)), "{text}");
        }
        // Les autres erreurs restent des erreurs ordinaires.
        for e in [AiError::NotLinked, AiError::ReauthRequired("x".into()), AiError::Unavailable("x".into())] {
            assert!(!is_usage_limit(&e.to_string()), "{e}");
        }
    }

    #[test]
    fn account_modes_are_distinct() {
        assert_eq!(AccountMode::of_link(None), AccountMode::None);
        assert_eq!(AccountMode::of_link(Some(&LinkStatus::default())), AccountMode::None);
        assert_eq!(AccountMode::of_link(Some(&linked(ProviderKind::Chatgpt))), AccountMode::ChatgptPlan);
        assert_eq!(AccountMode::of(ProviderKind::ClaudeSubscription), AccountMode::ClaudePlan);
        for p in [ProviderKind::ClaudeConsole, ProviderKind::OpenaiApiKey, ProviderKind::AnthropicApiKey] {
            assert_eq!(AccountMode::of(p), AccountMode::PayAsYouGo);
            assert!(account_mode_fr(p).contains("facturation à l'usage"), "{p:?}");
        }
        assert_eq!(account_mode_fr(ProviderKind::Chatgpt), "Forfait ChatGPT");
        // Seul le mode ChatGPT parle du forfait ChatGPT ; tous les libellés diffèrent.
        let texts: Vec<&str> = ProviderKind::ALL.iter().map(|p| account_mode_fr(*p)).collect();
        for (i, t) in texts.iter().enumerate() {
            assert_eq!(t.contains("ChatGPT"), i == 0, "{t}");
            assert!(!t.contains("Claude Code"), "règles de marque");
            assert_eq!(texts.iter().filter(|x| *x == t).count(), 1);
        }
        let codes: std::collections::HashSet<i32> =
            [AccountMode::None, AccountMode::ChatgptPlan, AccountMode::ClaudePlan, AccountMode::PayAsYouGo]
                .iter()
                .map(|m| m.code())
                .collect();
        assert_eq!(codes.len(), 4);
        assert_eq!(
            account_mode_line(Some(&linked(ProviderKind::OpenaiApiKey))),
            "Clé API OpenAI · facturation à l'usage"
        );
        assert_eq!(account_mode_line(None), "");
        assert!(billing_fr(ProviderKind::Chatgpt).contains("forfait ChatGPT"));
    }

    #[test]
    fn plan_intro_is_shown_once() {
        let mut i = PlanIntro::new(false);
        // Pas de compte, puis une clé API : rien.
        assert_eq!(i.on_link(None), IntroChange::Nothing);
        assert_eq!(i.on_link(Some(&linked(ProviderKind::OpenaiApiKey))), IntroChange::Nothing);
        // Première liaison ChatGPT : la fenêtre s'ouvre, une seule fois.
        assert_eq!(i.on_link(Some(&linked(ProviderKind::Chatgpt))), IntroChange::Show);
        assert_eq!(i.on_link(Some(&linked(ProviderKind::Chatgpt))), IntroChange::Nothing);
        assert!(i.dismiss(), "à enregistrer");
        assert!(!i.dismiss(), "déjà fermée");
        // Déconnexion puis nouvelle liaison ChatGPT : plus jamais.
        assert_eq!(i.on_link(Some(&LinkStatus::default())), IntroChange::Nothing);
        assert_eq!(i.on_link(Some(&linked(ProviderKind::Chatgpt))), IntroChange::Nothing);
        // Indicateur déjà enregistré (redémarrage) : jamais.
        let mut i = PlanIntro::new(true);
        assert_eq!(i.on_link(Some(&linked(ProviderKind::Chatgpt))), IntroChange::Nothing);
        // Compte changé avant « Compris » : fenêtre retirée, reproposée à la prochaine liaison.
        let mut i = PlanIntro::new(false);
        assert_eq!(i.on_link(Some(&linked(ProviderKind::Chatgpt))), IntroChange::Show);
        assert_eq!(i.on_link(Some(&linked(ProviderKind::AnthropicApiKey))), IntroChange::Hide);
        assert!(!i.seen && !i.dismiss());
        assert_eq!(i.on_link(Some(&linked(ProviderKind::Chatgpt))), IntroChange::Show);
    }

    #[test]
    fn chatgpt_usage_limit_state() {
        let limit =
            "Limite d'usage atteinte : la limite d'utilisation de votre forfait ChatGPT pour Osmose est atteinte.";
        let mut h = hub_ready();
        assert_eq!(h.plan_strip(), PlanStrip::InUse);
        h.send(Conv::Assistant, "Bonjour");
        h.started(Conv::Assistant, "r1");
        let fx = h.on_event(AgentEvent::Failed { request_id: "r1".into(), message: limit.into() });
        assert!(fx.contains(&Effect::Plan) && fx.contains(&Effect::Refresh(Conv::Assistant)), "{fx:?}");
        assert_eq!(h.assistant.entries.last().unwrap().kind, EntryKind::UsageLimit);
        assert_eq!(h.plan_strip(), PlanStrip::Limited);
        assert!(!h.is_busy(Conv::Assistant));
        // Limite d'une requête étrangère (osm ask) : rien ne change ici.
        let mut h2 = hub_ready();
        assert!(h2.on_event(AgentEvent::Failed { request_id: "r-cli".into(), message: limit.into() }).is_empty());
        assert_eq!(h2.plan_strip(), PlanStrip::InUse);
        // La requête suivante aboutit : le bandeau revient à l'état normal.
        h.send(Conv::Assistant, "Encore");
        h.started(Conv::Assistant, "r2");
        let fx = h.on_event(AgentEvent::Done { request_id: "r2".into(), final_text: "ok".into() });
        assert!(fx.contains(&Effect::Plan));
        assert_eq!(h.plan_strip(), PlanStrip::InUse);
        // Accueil : même carte.
        h.send(Conv::Onboarding, "Bonjour");
        h.started(Conv::Onboarding, "r3");
        h.on_event(AgentEvent::Failed { request_id: "r3".into(), message: limit.into() });
        assert_eq!(h.onboarding.entries.last().unwrap().kind, EntryKind::UsageLimit);
        assert_eq!(h.plan_strip(), PlanStrip::Limited);
        // Passage à une clé API : plus de bandeau, état levé.
        let fx = h.on_event(AgentEvent::Link(linked(ProviderKind::OpenaiApiKey)));
        assert_eq!(fx, vec![Effect::Gate, Effect::Plan]);
        assert!(!h.usage_limited);
        assert_eq!(h.plan_strip(), PlanStrip::Hidden);
        // Avec une clé API, une limite reste une erreur ordinaire.
        h.send(Conv::Assistant, "x");
        h.started(Conv::Assistant, "r4");
        let fx = h.on_event(AgentEvent::Failed {
            request_id: "r4".into(),
            message: "Limite d'usage atteinte : crédit API OpenAI épuisé.".into(),
        });
        assert!(!fx.contains(&Effect::Plan));
        assert_eq!(h.assistant.entries.last().unwrap().kind, EntryKind::Error);
        assert_eq!(h.plan_strip(), PlanStrip::Hidden);
    }

    #[test]
    fn hub_forgets_old_requests() {
        let mut h = hub_ready();
        for i in 0..(MAX_TRACKED_REQUESTS + 50) {
            assert!(h.send(Conv::Assistant, "x"));
            h.started(Conv::Assistant, &format!("r{i}"));
            h.on_event(AgentEvent::Done { request_id: format!("r{i}"), final_text: "ok".into() });
        }
        assert!(h.requests.len() <= MAX_TRACKED_REQUESTS + 1);
        // La dernière requête reste connue.
        assert!(h.owner(&format!("r{}", MAX_TRACKED_REQUESTS + 49)).is_some());
    }
}
