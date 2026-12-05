//! Interfaces D-Bus d'Osmose.
//!
//! Les proxys ci-dessous **définissent le contrat** : chaque serveur (`#[zbus::interface]`)
//! doit exposer exactement ces méthodes/signaux, avec les mêmes noms et types.
//! Les charges utiles complexes circulent en JSON (types de [`crate::broker`] et
//! [`crate::assistant`]) pour rester simples à valider et à faire évoluer.
//!
//! | Service | Bus | Processus | Rôle |
//! |---|---|---|---|
//! | `org.osmose.Broker1` | système | `osmose-broker` (root) | actions système validées + polkit + audit |
//! | `org.osmose.Assistant1` | session | `osmosed` (utilisateur) | IA, connexion, propositions, exécution d'outils |
//! | `org.osmose.Shell1` | session | `osmose-shell` (utilisateur) | fenêtres (assistant, porte d'accès, dialogues) |

pub const BROKER_BUS_NAME: &str = "org.osmose.Broker1";
pub const BROKER_PATH: &str = "/org/osmose/Broker1";
pub const BROKER_INTERFACE: &str = "org.osmose.Broker1";

pub const ASSISTANT_BUS_NAME: &str = "org.osmose.Assistant1";
pub const ASSISTANT_PATH: &str = "/org/osmose/Assistant1";
pub const ASSISTANT_INTERFACE: &str = "org.osmose.Assistant1";

pub const SHELL_BUS_NAME: &str = "org.osmose.Shell1";
pub const SHELL_PATH: &str = "/org/osmose/Shell1";
pub const SHELL_INTERFACE: &str = "org.osmose.Shell1";

/// Broker système (root). Toute méthode valide l'action reçue, vérifie l'autorisation
/// polkit de l'appelant (`PolkitClass::action_id`), journalise dans journald
/// (`SYSLOG_IDENTIFIER=osmose-broker`, uid appelant, action **sans** `user_only`), puis exécute.
#[zbus::proxy(
    interface = "org.osmose.Broker1",
    default_service = "org.osmose.Broker1",
    default_path = "/org/osmose/Broker1"
)]
pub trait Broker {
    /// Exécute `action_json` (JSON de `BrokerAction`) et renvoie le JSON d'`ActionResult`.
    /// Une action invalide ou refusée renvoie un `ActionResult` avec `ok=false` (pas d'erreur D-Bus).
    fn execute(&self, action_json: &str) -> zbus::Result<String>;

    /// Valide `action_json` sans l'exécuter ; renvoie le JSON d'`ActionResult`
    /// (`ok` = valide, `message` = description française).
    fn describe(&self, action_json: &str) -> zbus::Result<String>;

    /// Version du broker et du contrat, ex. `"0.1.0/1"`.
    #[zbus(property)]
    fn version(&self) -> zbus::Result<String>;
}

/// Agent IA de session.
#[zbus::proxy(
    interface = "org.osmose.Assistant1",
    default_service = "org.osmose.Assistant1",
    default_path = "/org/osmose/Assistant1"
)]
pub trait Assistant {
    /// JSON de `LinkStatus` du fournisseur actif (porte d'accès de la session).
    fn link_status(&self) -> zbus::Result<String>;

    /// Démarre une connexion (`provider` = `ProviderKind::as_str`). Renvoie le JSON de `LoginChallenge`.
    /// Pour ChatGPT, l'écoute loopback est lancée et la connexion se termine seule quand le
    /// navigateur revient ; `link_status` passe alors à `linked=true`.
    fn start_login(&self, provider: &str) -> zbus::Result<String>;

    /// Termine une connexion avec l'URL de retour collée par l'utilisateur (ChatGPT) ou,
    /// pour une clé API, avec la clé elle-même. Renvoie le JSON de `LinkStatus`.
    fn complete_login(&self, provider: &str, callback_url_or_key: &str) -> zbus::Result<String>;

    /// Déconnecte (révocation distante si possible) ; renvoie le JSON de `LinkStatus`.
    fn logout(&self, provider: &str) -> zbus::Result<String>;

    /// Choisit le fournisseur actif parmi ceux déjà liés.
    fn set_active_provider(&self, provider: &str) -> zbus::Result<String>;

    /// Pose une question. `client` = `shell` | `cli`. Renvoie un `request_id` ; la réponse arrive
    /// par les signaux `delta`, `tool_proposal`, `tool_activity`, `user_only`, `done`, `failed`.
    fn ask(&self, conversation_id: &str, prompt: &str, client: &str) -> zbus::Result<String>;

    /// Répond à une `ToolProposal`.
    fn confirm(&self, request_id: &str, proposal_id: &str, approved: bool) -> zbus::Result<()>;

    /// Annule une requête en cours.
    fn cancel(&self, request_id: &str) -> zbus::Result<()>;

    /// Oublie l'historique d'une conversation.
    fn reset_conversation(&self, conversation_id: &str) -> zbus::Result<()>;

    /// Confirmation hors conversation (osmose-mcp, osmose-winrun) : `invocation_json` est le JSON
    /// d'une `ToolInvocation`. Émet `tool_proposal` avec l'origine `external`, attend la réponse
    /// (5 min max) et renvoie un jeton à usage unique (`""` si refusé ou délai dépassé).
    fn request_confirmation(&self, tool: &str, invocation_json: &str) -> zbus::Result<String>;

    /// Exécute une `ToolInvocation` validée. Si elle exige une confirmation, `token` doit être
    /// le jeton renvoyé par `request_confirmation` pour **cette même** invocation (sinon refus).
    /// Renvoie le JSON d'`ActionResult` ; `user_only` est émis séparément par le signal `user_only`.
    fn execute_tool(&self, invocation_json: &str, token: &str) -> zbus::Result<String>;

    /// JSON du `Profile`.
    fn get_profile(&self) -> zbus::Result<String>;
    /// Remplace le `Profile` (JSON) et l'applique au bureau.
    fn set_profile(&self, profile_json: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    fn delta(&self, request_id: &str, text: &str) -> zbus::Result<()>;
    /// `proposal_json` = JSON de `ToolProposal`.
    #[zbus(signal)]
    fn tool_proposal(&self, request_id: &str, proposal_json: &str) -> zbus::Result<()>;
    /// Une action est en cours ou terminée (résumé français, pour affichage).
    #[zbus(signal)]
    fn tool_activity(&self, request_id: &str, summary: &str) -> zbus::Result<()>;
    /// Données réservées à l'utilisateur (ex. config WireGuard + QR). Jamais envoyées au modèle.
    #[zbus(signal)]
    fn user_only(&self, request_id: &str, payload_json: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    fn done(&self, request_id: &str, final_text: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    fn failed(&self, request_id: &str, message: &str) -> zbus::Result<()>;
    /// Le statut de liaison a changé (JSON de `LinkStatus`).
    #[zbus(signal)]
    fn link_changed(&self, status_json: &str) -> zbus::Result<()>;
}

/// Interface graphique de session (instance unique).
#[zbus::proxy(
    interface = "org.osmose.Shell1",
    default_service = "org.osmose.Shell1",
    default_path = "/org/osmose/Shell1"
)]
pub trait Shell {
    /// Affiche/masque l'assistant (raccourci Super+Espace).
    fn toggle_assistant(&self) -> zbus::Result<()>;
    /// Affiche la porte d'accès / l'accueil (plein écran tant qu'aucun compte n'est lié).
    fn show_gate(&self) -> zbus::Result<()>;
    /// Affiche une notification simple.
    fn notify(&self, title: &str, body: &str) -> zbus::Result<()>;
}
