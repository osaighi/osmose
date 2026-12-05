//! Abonnement Claude par le programme officiel `claude`, exécuté **sans modification**.
//!
//! Osmose ne lit, ne copie, n'analyse ni ne journalise jamais les identifiants de ce programme ni
//! ses fichiers (`~/.claude*`, `~/.config/claude*`) : chaque utilisateur s'y connecte lui-même
//! (`claude auth login`) ; l'état de connexion vient uniquement de `claude auth status` (code de
//! sortie + champ `authMethod`).
//!
//! Le programme exécute sa propre boucle d'agent ([`Provider::external_agent`]) ; les outils
//! d'Osmose lui sont fournis exclusivement par le serveur MCP `osmose-mcp` :
//!
//! ```text
//! printf '%s' "<prompt>" | claude -p --output-format stream-json --verbose --strict-mcp-config
//!        --mcp-config <~/.config/osmose/claude-mcp.json> --tools "" --allowedTools "mcp__osmose__*"
//!        --append-system-prompt-file <fichier> --system-prompt-snapshot off [--resume <session>]
//! ```
//!
//! - `--tools ""` retire tous les outils intégrés (fichiers, shell, web) ; `--strict-mcp-config`
//!   ignore toute autre configuration MCP ; seuls les outils `mcp__osmose__*` sont autorisés.
//! - **Rien de personnel sur la ligne de commande** (`/proc/<pid>/cmdline` est lisible par tous
//!   les utilisateurs locaux) : le prompt passe par l'entrée standard (`claude -p` sans prompt
//!   positionnel le lit sur stdin, fermée ensuite) ; sans instructions propres à la requête,
//!   `<fichier>` est `/usr/share/osmose/claude-system.md` ; sinon c'est une copie privée (`0600`,
//!   dossier `0700`, supprimée à la fin de la requête) de ce fichier suivie d'une ligne vide et des
//!   instructions (profil, préférences), ce qui équivaut à `--append-system-prompt-file` +
//!   `--append-system-prompt` sans exposer ces dernières.
//! - `--system-prompt-snapshot off` : par défaut, Claude Code fige le prompt système au premier
//!   échange d'une conversation et l'ignore ensuite à la reprise (`--resume`) ; ici, il est
//!   reconstruit à chaque requête pour que le profil à jour s'applique aux conversations reprises.
//!   Cette option exige Claude Code [`MIN_VERSION`] ou plus récent : la version est vérifiée une
//!   fois (`claude --version`) avant la première requête.
//! - Le processus est placé dans son propre groupe ; s'il est abandonné (requête annulée), tout le
//!   groupe reçoit SIGTERM puis SIGKILL après un délai de grâce.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use async_trait::async_trait;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use osmose_proto::assistant::{AiSettings, LinkStatus, LoginChallenge, ProviderKind};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch};

use crate::types::{TurnEvent, TurnOutcome, TurnRequest};
use crate::util::{clean_code, clean_text, find_executable};
use crate::{AiError, Provider};

/// Motif des outils autorisés (serveur MCP `osmose`).
pub const ALLOWED_TOOLS: &str = "mcp__osmose__*";
/// Préfixe des noms d'outils MCP d'Osmose vus par `claude`.
pub const TOOL_PREFIX: &str = "mcp__osmose__";
/// Commande d'installation proposée quand `claude` est absent.
pub const INSTALL_COMMAND: [&str; 3] = [osmose_proto::paths::BIN_OSM, "claude", "install"];
/// Taille maximale d'une ligne `stream-json`.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// Délai maximal de `claude auth status` / `claude auth logout` / `claude --version`.
const AUTH_TIMEOUT: Duration = Duration::from_secs(30);
/// Version minimale de Claude Code : `--system-prompt-snapshot` (v2.1.257).
pub const MIN_VERSION: (u32, u32, u32) = (2, 1, 257);
/// Taille maximale d'une demande (Claude Code limite l'entrée standard à 10 Mo).
pub const MAX_PROMPT_BYTES: usize = 1024 * 1024;
/// Taille maximale du prompt système partagé recopié avec les instructions.
const MAX_SYSTEM_PROMPT_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ClaudeCodeConfig {
    /// Chemin imposé du programme (tests) ; sinon recherche dans `PATH` puis `~/.local/bin/claude`.
    pub program: Option<PathBuf>,
    pub path_env: Option<OsString>,
    pub home: PathBuf,
    /// Configuration MCP écrite par Osmose ([`osmose_proto::paths::claude_mcp_config`]).
    pub mcp_config: PathBuf,
    /// Prompt système ajouté ([`osmose_proto::paths::CLAUDE_SYSTEM_PROMPT`]).
    pub system_prompt_file: PathBuf,
    /// Serveur MCP d'Osmose ([`osmose_proto::paths::BIN_MCP`]).
    pub mcp_server: PathBuf,
    /// Répertoire de travail du programme : dossier dédié et vide, stable entre les requêtes
    /// (`--resume` retrouve les conversations par répertoire), sans fichier de projet étranger.
    /// `None` : le dossier personnel.
    pub workdir: Option<PathBuf>,
    /// Délai entre SIGTERM et SIGKILL à l'abandon.
    pub kill_grace: Duration,
    /// Dossier privé (`0700`) des prompts système propres à une requête (fichiers `0600`
    /// supprimés à la fin de la requête) : `$XDG_RUNTIME_DIR/osmose/claude` (tmpfs), sinon
    /// `~/.local/state/osmose/claude-prompts`.
    pub prompt_dir: PathBuf,
}

/// Dossier par défaut des prompts système propres à une requête.
fn default_prompt_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        Some(d) if d.is_absolute() => d.join(osmose_proto::paths::PREFIX).join("claude"),
        _ => osmose_proto::paths::user_state_dir().join("claude-prompts"),
    }
}

impl ClaudeCodeConfig {
    pub fn user_default() -> Self {
        Self {
            program: None,
            path_env: std::env::var_os("PATH"),
            home: crate::util::home_dir(),
            mcp_config: osmose_proto::paths::claude_mcp_config(),
            system_prompt_file: PathBuf::from(osmose_proto::paths::CLAUDE_SYSTEM_PROMPT),
            mcp_server: PathBuf::from(osmose_proto::paths::BIN_MCP),
            workdir: Some(osmose_proto::paths::user_state_dir().join("claude")),
            kill_grace: Duration::from_secs(3),
            prompt_dir: default_prompt_dir(),
        }
    }
}

pub struct ClaudeCode {
    #[allow(dead_code)]
    settings: AiSettings,
    kind: ProviderKind,
    status_tx: watch::Sender<LinkStatus>,
    cfg: ClaudeCodeConfig,
    /// Programme dont la version a déjà été vérifiée (une seule vérification par chemin).
    version_checked: StdMutex<Option<PathBuf>>,
}

/// Identifiant de session acceptable pour `--resume` (jamais lu comme une option).
pub fn valid_session_id(s: &str) -> bool {
    s.len() <= 128
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

/// Version `x.y.z` en tête de la sortie de `claude --version` (`2.1.335 (Claude Code)`).
pub fn parse_version(out: &str) -> Option<(u32, u32, u32)> {
    let token = out.split_whitespace().next()?;
    let mut parts = token.splitn(3, '.');
    let mut num = |last: bool| -> Option<u32> {
        let p = parts.next()?;
        let digits: &str = if last { &p[..p.bytes().take_while(u8::is_ascii_digit).count()] } else { p };
        digits.parse().ok()
    };
    Some((num(false)?, num(false)?, num(true)?))
}

/// Prompt système passé à `--append-system-prompt-file`.
enum SystemPrompt {
    /// Fichier partagé du paquet (aucune instruction propre à la requête).
    Shared(PathBuf),
    /// Copie privée avec les instructions de la requête ; supprimée quand la valeur est abandonnée.
    Private(tempfile::NamedTempFile),
}

impl SystemPrompt {
    fn path(&self) -> &Path {
        match self {
            SystemPrompt::Shared(p) => p,
            SystemPrompt::Private(f) => f.path(),
        }
    }
}

/// Contenu de la configuration MCP (un seul serveur : `osmose-mcp`).
pub fn mcp_config_value(server: &Path) -> Value {
    json!({ "mcpServers": { "osmose": { "command": server.to_string_lossy(), "args": [] } } })
}

impl ClaudeCode {
    pub fn new(settings: AiSettings) -> Self {
        Self::with_config(settings, ClaudeCodeConfig::user_default())
    }

    pub fn with_config(settings: AiSettings, cfg: ClaudeCodeConfig) -> Self {
        let initial = LinkStatus { provider: Some(ProviderKind::ClaudeSubscription), ..LinkStatus::default() };
        Self {
            settings,
            kind: ProviderKind::ClaudeSubscription,
            status_tx: watch::channel(initial).0,
            cfg,
            version_checked: StdMutex::new(None),
        }
    }

    /// Programme `claude` : `PATH` puis `~/.local/bin/claude` (installation native).
    pub fn locate(&self) -> Option<PathBuf> {
        match &self.cfg.program {
            Some(p) => find_executable("claude", None, std::slice::from_ref(p)),
            None => find_executable("claude", self.cfg.path_env.as_deref(), &[self.cfg.home.join(".local/bin/claude")]),
        }
    }

    /// Arguments exacts de `claude` pour une requête. Ni le prompt (entrée standard) ni les
    /// instructions (fichier privé `system_prompt`) n'y figurent ; tous les chemins sont absolus.
    pub fn build_args(&self, system_prompt: &Path, session: Option<&str>) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec![
            "-p".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--strict-mcp-config".into(),
            "--mcp-config".into(),
            self.cfg.mcp_config.clone().into_os_string(),
            "--tools".into(),
            "".into(),
            "--allowedTools".into(),
            ALLOWED_TOOLS.into(),
            "--append-system-prompt-file".into(),
            system_prompt.as_os_str().to_owned(),
            "--system-prompt-snapshot".into(),
            "off".into(),
        ];
        if let Some(s) = session {
            a.push("--resume".into());
            a.push(s.into());
        }
        a
    }

    /// Écrit la configuration MCP si elle n'existe pas encore (fichier `0600`, écrit atomiquement).
    pub fn ensure_mcp_config(&self) -> std::io::Result<()> {
        let path = &self.cfg.mcp_config;
        if path.exists() {
            return Ok(());
        }
        let dir = path.parent().ok_or_else(|| std::io::Error::other("chemin de configuration MCP invalide"))?;
        if !dir.exists() {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        let data = serde_json::to_vec_pretty(&mcp_config_value(&self.cfg.mcp_server)).map_err(std::io::Error::other)?;
        crate::creds::write_atomic(dir, path, &data)
    }

    /// Prompt système de la requête : le fichier partagé seul, ou une copie privée (`0600`) suivie
    /// d'une ligne vide et des instructions de la requête.
    fn system_prompt(&self, instructions: &str) -> Result<SystemPrompt, AiError> {
        let shared = &self.cfg.system_prompt_file;
        let missing =
            || AiError::Unavailable(format!("fichier {} manquant : réinstallez le paquet osmose", shared.display()));
        let instructions = instructions.trim();
        if instructions.is_empty() {
            return if shared.is_file() { Ok(SystemPrompt::Shared(shared.clone())) } else { Err(missing()) };
        }
        let mut text = String::new();
        std::fs::File::open(shared).map_err(|_| missing())?.take(MAX_SYSTEM_PROMPT_BYTES).read_to_string(&mut text)?;
        let text = format!("{}\n\n{instructions}\n", text.trim_end());
        let dir = &self.cfg.prompt_dir;
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        // Créé avec O_EXCL et le mode 0600 ; supprimé à l'abandon de la valeur.
        let mut file = tempfile::Builder::new().prefix("system-").suffix(".md").tempfile_in(dir)?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.as_file().sync_all()?;
        Ok(SystemPrompt::Private(file))
    }

    /// Vérifie une fois par programme que `claude` accepte les options utilisées.
    async fn check_version(&self, program: &Path) -> Result<(), AiError> {
        if self.version_checked.lock().unwrap().as_deref() == Some(program) {
            return Ok(());
        }
        let out = self.run_short(program, &["--version"]).await?;
        match parse_version(&String::from_utf8_lossy(&out.stdout)) {
            Some(v) if v < MIN_VERSION => {
                let (a, b, c) = v;
                let (x, y, z) = MIN_VERSION;
                return Err(AiError::Unavailable(format!(
                    "la version installée de « claude » ({a}.{b}.{c}) est trop ancienne : la version {x}.{y}.{z} ou plus \
                     récente est nécessaire. Mettez-la à jour avec « claude update » dans un terminal."
                )));
            }
            Some(_) => {}
            // Sortie inattendue : la requête est tentée, ses erreurs seront signalées.
            None => tracing::warn!("version de « claude » illisible"),
        }
        *self.version_checked.lock().unwrap() = Some(program.to_path_buf());
        Ok(())
    }

    /// Répertoire de travail (créé en `0700` au besoin).
    fn workdir(&self) -> std::io::Result<PathBuf> {
        match &self.cfg.workdir {
            Some(d) => {
                if !d.is_dir() {
                    use std::os::unix::fs::DirBuilderExt;
                    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
                }
                Ok(d.clone())
            }
            None => Ok(self.cfg.home.clone()),
        }
    }

    /// Commande courte de `claude` (`auth status`, `auth logout`, `--version`), sortie standard lue.
    async fn run_short(&self, program: &Path, args: &[&str]) -> Result<std::process::Output, AiError> {
        let child = tokio::process::Command::new(program)
            .args(args)
            .current_dir(self.workdir()?)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| AiError::Unavailable(format!("impossible de lancer « claude » ({e})")))?;
        match tokio::time::timeout(AUTH_TIMEOUT, child.wait_with_output()).await {
            Ok(r) => Ok(r?),
            Err(_) => Err(AiError::Unavailable("« claude » ne répond pas".into())),
        }
    }

    async fn compute_status(&self, detail: Option<String>) -> LinkStatus {
        let mut st = LinkStatus { provider: Some(self.kind), detail, ..LinkStatus::default() };
        match self.locate() {
            None => {
                st.detail = Some(format!(
                    "Le programme « claude » n'est pas installé (commande : {}).",
                    INSTALL_COMMAND.join(" ")
                ))
            }
            Some(program) => match self.run_short(&program, &["auth", "status"]).await {
                Ok(out) => {
                    // Seul le champ `authMethod` est lu ; la sortie n'est ni conservée ni journalisée.
                    let method = serde_json::from_slice::<Value>(&out.stdout)
                        .ok()
                        .and_then(|v| v["authMethod"].as_str().map(clean_code))
                        .unwrap_or_default();
                    st.linked = out.status.success() && method != "none";
                    if st.linked {
                        st.account_label =
                            Some(if method == "claude.ai" { "Abonnement Claude" } else { "Compte Claude" }.into());
                    } else if st.detail.is_none() {
                        st.detail = Some("Non connecté : lancez la connexion à votre abonnement Claude.".into());
                    }
                }
                Err(e) => st.detail = Some(e.to_string()),
            },
        }
        self.status_tx.send_if_modified(|cur| {
            let changed = *cur != st;
            if changed {
                *cur = st.clone();
            }
            changed
        });
        st
    }
}

/// Termine le groupe de processus s'il est abandonné (SIGTERM, puis SIGKILL après le délai).
struct GroupGuard {
    pgid: Option<i32>,
    grace: Duration,
}

impl GroupGuard {
    fn disarm(&mut self) {
        self.pgid = None;
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        let Some(pgid) = self.pgid.take() else { return };
        let pid = Pid::from_raw(pgid);
        if killpg(pid, Signal::SIGTERM).is_err() {
            return;
        }
        let grace = self.grace;
        std::thread::spawn(move || {
            std::thread::sleep(grace);
            let _ = killpg(pid, Signal::SIGKILL);
        });
    }
}

/// Résultat de la lecture du flux `stream-json`.
#[derive(Default)]
struct StreamOutcome {
    session: Option<String>,
    final_text: Option<String>,
    error: Option<AiError>,
    emitted_text: bool,
}

impl StreamOutcome {
    fn on_line(&mut self, v: &Value, events: &mpsc::UnboundedSender<TurnEvent>) {
        if let Some(s) = v["session_id"].as_str().filter(|s| valid_session_id(s)) {
            self.session = Some(s.to_string());
        }
        match v["type"].as_str().unwrap_or("") {
            "assistant" => {
                // Les messages des sous-agents (parent_tool_use_id non nul) ne sont pas affichés.
                if !v["parent_tool_use_id"].is_null() {
                    return;
                }
                for block in v["message"]["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str().unwrap_or("") {
                        "text" => {
                            let t = block["text"].as_str().unwrap_or("");
                            if t.trim().is_empty() {
                                continue;
                            }
                            let t = if self.emitted_text { format!("\n\n{t}") } else { t.to_string() };
                            self.emitted_text = true;
                            let _ = events.send(TurnEvent::TextDelta(t));
                        }
                        "tool_use" => {
                            let name = block["name"].as_str().unwrap_or("");
                            let short = name.strip_prefix(TOOL_PREFIX).unwrap_or(name);
                            let _ = events.send(TurnEvent::ToolCallStarted(clean_code(short)));
                        }
                        _ => {}
                    }
                }
            }
            "result" => {
                let subtype = v["subtype"].as_str().unwrap_or("");
                let text = v["result"].as_str().unwrap_or("");
                if subtype == "success" && !v["is_error"].as_bool().unwrap_or(false) {
                    self.final_text = Some(text.to_string());
                    return;
                }
                let detail = v["errors"]
                    .as_array()
                    .and_then(|e| e.first())
                    .and_then(|e| e.as_str().map(str::to_string).or_else(|| e["message"].as_str().map(str::to_string)))
                    .unwrap_or_else(|| text.to_string());
                let detail = clean_text(&detail, 300);
                let low = detail.to_ascii_lowercase();
                self.error = Some(if low.contains("login") || low.contains("authenticat") {
                    AiError::ReauthRequired("abonnement Claude non connecté ; relancez la connexion".into())
                } else if subtype == "error_max_turns" {
                    AiError::Rejected("la demande a demandé trop d'étapes ; reformulez-la plus précisément".into())
                } else if low.contains("limit") {
                    AiError::UsageLimit(if detail.is_empty() { "limite d'utilisation atteinte".into() } else { detail })
                } else {
                    AiError::Unavailable(format!(
                        "« claude » a signalé une erreur ({}){}",
                        clean_code(subtype),
                        if detail.is_empty() { String::new() } else { format!(" : {detail}") }
                    ))
                });
            }
            _ => {}
        }
    }
}

#[async_trait]
impl Provider for ClaudeCode {
    fn kind(&self) -> ProviderKind {
        self.kind
    }

    async fn status(&self) -> LinkStatus {
        self.compute_status(None).await
    }

    fn status_watch(&self) -> watch::Receiver<LinkStatus> {
        self.status_tx.subscribe()
    }

    async fn start_login(&self) -> Result<LoginChallenge, AiError> {
        let Some(program) = self.locate() else {
            return Ok(LoginChallenge {
                provider: Some(self.kind),
                terminal_command: Some(INSTALL_COMMAND.iter().map(|s| s.to_string()).collect()),
                instructions_fr:
                    "Le programme officiel « claude » d'Anthropic n'est pas installé. Un terminal va lancer \
                    « osm claude install » pour l'installer ; relancez ensuite la connexion."
                        .into(),
                ..LoginChallenge::default()
            });
        };
        Ok(LoginChallenge {
            provider: Some(self.kind),
            authorize_url: None,
            callback_port: None,
            accepts_callback_paste: false,
            terminal_command: Some(vec![program.to_string_lossy().into_owned(), "auth".into(), "login".into()]),
            instructions_fr: "Un terminal lance la connexion du programme officiel « claude » d'Anthropic. Suivez ses \
                instructions : ouvrez l'adresse affichée dans un navigateur, connectez-vous avec votre abonnement \
                Claude, puis revenez au terminal si un code vous est demandé. Osmose ne voit jamais vos identifiants."
                .into(),
        })
    }

    async fn complete_login(&self, _input: &str) -> Result<LinkStatus, AiError> {
        Err(AiError::Unsupported("la connexion se termine dans le terminal (claude auth login)".into()))
    }

    async fn logout(&self) -> Result<LinkStatus, AiError> {
        let Some(program) = self.locate() else {
            return Ok(self.compute_status(None).await);
        };
        let out = self.run_short(&program, &["auth", "logout"]).await?;
        let detail = if out.status.success() {
            "Déconnecté de votre abonnement Claude sur cette machine."
        } else {
            "La déconnexion a échoué ; lancez « claude auth logout » dans un terminal."
        };
        Ok(self.compute_status(Some(detail.into())).await)
    }

    async fn turn(
        &self,
        _req: &TurnRequest,
        _events: &mpsc::UnboundedSender<TurnEvent>,
    ) -> Result<TurnOutcome, AiError> {
        Err(AiError::Unsupported("ce fournisseur exécute sa propre boucle d'agent (run_external)".into()))
    }

    fn external_agent(&self) -> bool {
        true
    }

    async fn run_external(
        &self,
        prompt: &str,
        instructions: &str,
        session: Option<&str>,
        events: &mpsc::UnboundedSender<TurnEvent>,
    ) -> Result<(String, Option<String>), AiError> {
        let program = self.locate().ok_or_else(|| {
            AiError::Unavailable(format!(
                "le programme « claude » n'est pas installé ; lancez « {} »",
                INSTALL_COMMAND.join(" ")
            ))
        })?;
        if prompt.trim().is_empty() {
            return Err(AiError::Rejected("demande vide".into()));
        }
        if prompt.len() > MAX_PROMPT_BYTES {
            return Err(AiError::Rejected("demande trop longue".into()));
        }
        if let Some(s) = session
            && !valid_session_id(s)
        {
            return Err(AiError::Rejected("identifiant de conversation invalide".into()));
        }
        self.check_version(&program).await?;
        self.ensure_mcp_config()?;
        // Conservé jusqu'à la fin de la requête (le fichier privé est supprimé ensuite).
        let system_prompt = self.system_prompt(instructions)?;
        let mut child = tokio::process::Command::new(&program)
            .args(self.build_args(system_prompt.path(), session))
            .current_dir(self.workdir()?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|e| AiError::Unavailable(format!("impossible de lancer « claude » ({e})")))?;
        let guard_pgid = child.id();
        let mut guard = GroupGuard { pgid: guard_pgid.and_then(|p| i32::try_from(p).ok()), grace: self.cfg.kill_grace };
        // Le prompt passe par l'entrée standard, fermée aussitôt écrite (jamais sur la ligne de
        // commande). Écriture dans une tâche : la sortie est lue en même temps.
        let mut stdin =
            child.stdin.take().ok_or_else(|| AiError::Internal("entrée de « claude » indisponible".into()))?;
        let input = prompt.as_bytes().to_vec();
        let writer = tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        });
        let stdout =
            child.stdout.take().ok_or_else(|| AiError::Internal("sortie de « claude » indisponible".into()))?;
        let mut reader = BufReader::new(stdout);
        let mut outcome = StreamOutcome::default();
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line).await?;
            if n == 0 {
                break;
            }
            if line.len() > MAX_LINE {
                return Err(AiError::Protocol("ligne de sortie de « claude » trop longue".into()));
            }
            let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
            outcome.on_line(&v, events);
        }
        let status = child.wait().await?;
        guard.disarm();
        writer.abort();
        drop(system_prompt);
        // Processus restants du groupe (serveur MCP…) : arrêt demandé.
        if let Some(pgid) = guard_pgid.and_then(|p| i32::try_from(p).ok()) {
            let _ = killpg(Pid::from_raw(pgid), Signal::SIGTERM);
        }
        if let Some(e) = outcome.error {
            return Err(e);
        }
        match outcome.final_text {
            Some(text) => Ok((text, outcome.session)),
            None => Err(AiError::Unavailable(match status.code() {
                Some(c) => format!("« claude » s'est arrêté sans réponse (code {c})"),
                None => "« claude » a été interrompu".into(),
            })),
        }
    }
}

#[cfg(test)]
mod tests;
