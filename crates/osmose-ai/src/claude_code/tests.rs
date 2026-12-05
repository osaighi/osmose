use std::os::unix::fs::PermissionsExt;

use super::*;

const SESSION: &str = "4f1c2d3e-aaaa-4bbb-8ccc-0123456789ab";

/// Programme `claude` factice : `--version`, `auth status|logout`, sinon enregistre ses arguments
/// (séparés par NUL), son entrée standard et une copie du prompt système (avec son mode), puis
/// rejoue `transcript.jsonl`.
const FAKE: &str = r#"#!/bin/sh
d=$(dirname "$0")
if [ "$1" = "--version" ]; then
  echo x >> "$d/version-calls"
  if [ -f "$d/version" ]; then cat "$d/version"; else echo "2.1.335 (Claude Code)"; fi
  exit 0
fi
if [ "$1" = "auth" ]; then
  case "$2" in
    status)
      if [ -f "$d/logged-in" ]; then echo '{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty"}'; exit 0; fi
      echo '{"loggedIn":false,"authMethod":"none","apiProvider":"firstParty"}'; exit 1 ;;
    logout) rm -f "$d/logged-in"; exit 0 ;;
    *) exit 2 ;;
  esac
fi
: > "$d/argv"
prev=
for a in "$@"; do
  printf '%s\0' "$a" >> "$d/argv"
  if [ "$prev" = "--append-system-prompt-file" ]; then
    cp "$a" "$d/system-prompt"; stat -c %a "$a" > "$d/system-prompt-mode"
  fi
  prev=$a
done
tr '\0' ' ' < /proc/$$/cmdline > "$d/cmdline"
cat > "$d/stdin"
cat "$d/transcript.jsonl"
if [ -f "$d/hang" ]; then
  sleep 30 &
  echo $! > "$d/sleep_pid"
  wait
fi
"#;

struct Env {
    dir: tempfile::TempDir,
    cc: ClaudeCode,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let prog = bin.join("claude");
        std::fs::write(&prog, FAKE).unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = Self::config(dir.path(), Some(bin.into_os_string()));
        Self { cc: ClaudeCode::with_config(AiSettings::default(), cfg), dir }
    }

    fn config(dir: &Path, path_env: Option<OsString>) -> ClaudeCodeConfig {
        let share = dir.join("share");
        std::fs::create_dir_all(&share).unwrap();
        std::fs::write(share.join("claude-system.md"), SHARED_PROMPT).unwrap();
        ClaudeCodeConfig {
            program: None,
            path_env,
            home: dir.join("home"),
            mcp_config: dir.join("home/.config/osmose/claude-mcp.json"),
            system_prompt_file: share.join("claude-system.md"),
            mcp_server: PathBuf::from("/usr/bin/osmose-mcp"),
            workdir: Some(dir.join("state/claude")),
            kill_grace: Duration::from_millis(200),
            prompt_dir: dir.join("run/osmose/claude"),
        }
    }

    fn shared(&self) -> String {
        self.dir.path().join("share/claude-system.md").to_string_lossy().into_owned()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join("bin").join(name)).unwrap()
    }

    fn program(&self) -> PathBuf {
        self.dir.path().join("bin/claude")
    }

    fn transcript(&self, lines: &[Value]) {
        let mut s: String = lines.iter().map(|l| format!("{l}\n")).collect();
        s.push_str("ligne qui n'est pas du JSON\n");
        std::fs::write(self.dir.path().join("bin/transcript.jsonl"), s).unwrap();
    }

    fn argv(&self) -> Vec<String> {
        let raw = std::fs::read(self.dir.path().join("bin/argv")).unwrap();
        // Chaque argument est suivi d'un NUL ; les arguments vides (`--tools ""`) sont conservés.
        let raw = raw.strip_suffix(&[0]).unwrap_or(&raw);
        raw.split(|b| *b == 0).map(|s| String::from_utf8(s.to_vec()).unwrap()).collect()
    }
}

const SHARED_PROMPT: &str = "You are the Osmose assistant.\n";

/// Arguments attendus pour une requête (sans `--resume`).
fn expected_args(env: &Env, system_prompt: &str) -> Vec<String> {
    let mcp = env.dir.path().join("home/.config/osmose/claude-mcp.json").to_string_lossy().into_owned();
    [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--strict-mcp-config",
        "--mcp-config",
        &mcp,
        "--tools",
        "",
        "--allowedTools",
        "mcp__osmose__*",
        "--append-system-prompt-file",
        system_prompt,
        "--system-prompt-snapshot",
        "off",
    ]
    .map(str::to_string)
    .to_vec()
}

fn ok_transcript() -> Vec<Value> {
    vec![
        json!({"type": "system", "subtype": "init", "session_id": SESSION, "tools": ["mcp__osmose__system_info"],
               "mcp_servers": [{"name": "osmose", "status": "connected"}]}),
        json!({"type": "assistant", "parent_tool_use_id": null, "session_id": SESSION, "message": {"role": "assistant", "content": [
            {"type": "text", "text": "Je regarde."},
            {"type": "tool_use", "id": "toolu_1", "name": "mcp__osmose__system_info", "input": {}}]}}),
        json!({"type": "user", "parent_tool_use_id": null, "session_id": SESSION, "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"}]}}),
        json!({"type": "assistant", "parent_tool_use_id": "toolu_9", "session_id": SESSION, "message": {"content": [
            {"type": "text", "text": "message d'un sous-agent"}]}}),
        json!({"type": "assistant", "parent_tool_use_id": null, "session_id": SESSION, "message": {"content": [
            {"type": "text", "text": "Tout va bien."}]}}),
        json!({"type": "result", "subtype": "success", "is_error": false, "result": "Tout va bien.", "session_id": SESSION,
               "num_turns": 2, "total_cost_usd": 0.01}),
    ]
}

fn drain(rx: &mut mpsc::UnboundedReceiver<TurnEvent>) -> Vec<TurnEvent> {
    let mut v = Vec::new();
    while let Ok(e) = rx.try_recv() {
        v.push(e);
    }
    v
}

#[test]
fn exact_arguments() {
    let env = Env::new();
    let shared = env.shared();
    let args: Vec<String> =
        env.cc.build_args(Path::new(&shared), None).into_iter().map(|a| a.into_string().unwrap()).collect();
    assert_eq!(args, expected_args(&env, &shared));
    let args: Vec<String> = env
        .cc
        .build_args(Path::new("/run/user/1000/osmose/claude/system-x.md"), Some(SESSION))
        .into_iter()
        .map(|a| a.into_string().unwrap())
        .collect();
    assert_eq!(args[12], "/run/user/1000/osmose/claude/system-x.md");
    assert_eq!(args[15..], ["--resume", SESSION]);
    assert!(valid_session_id(SESSION));
    assert!(!valid_session_id("../../etc"));
    assert!(!valid_session_id("--help x"));
    assert!(!valid_session_id("-abc"), "un identifiant ne doit pas pouvoir être lu comme une option");
    assert!(!valid_session_id(""));
}

#[test]
fn version_parsing() {
    assert_eq!(parse_version("2.1.335 (Claude Code)\n"), Some((2, 1, 335)));
    assert_eq!(parse_version("2.1.257"), Some((2, 1, 257)));
    assert_eq!(parse_version("2.2.0-beta.1 (Claude Code)"), Some((2, 2, 0)));
    assert_eq!(parse_version("Claude Code"), None);
    assert_eq!(parse_version("2.1"), None);
    assert_eq!(parse_version(""), None);
    assert!(parse_version("2.1.256").unwrap() < MIN_VERSION);
    assert!(parse_version("2.1.257").unwrap() >= MIN_VERSION);
    assert!(parse_version("3.0.0").unwrap() > MIN_VERSION);
}

#[tokio::test]
async fn run_external_spawns_exact_argv_and_parses_stream() {
    let env = Env::new();
    assert_eq!(env.cc.locate().as_deref(), Some(env.program().as_path()));
    assert!(env.cc.external_agent());
    env.transcript(&ok_transcript());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (text, session) =
        env.cc.run_external("Est-ce que tout va bien ?", "Réponds en français.", None, &tx).await.unwrap();
    assert_eq!(text, "Tout va bien.");
    assert_eq!(session.as_deref(), Some(SESSION));
    let argv = env.argv();
    let private = argv[12].clone();
    assert!(Path::new(&private).starts_with(env.dir.path().join("run/osmose/claude")), "{private}");
    assert_eq!(argv, expected_args(&env, &private));
    // Prompt sur l'entrée standard ; instructions dans la copie privée du prompt système.
    assert_eq!(env.read("stdin"), "Est-ce que tout va bien ?");
    assert_eq!(env.read("system-prompt"), "You are the Osmose assistant.\n\nRéponds en français.\n");
    let wd = env.dir.path().join("state/claude");
    assert_eq!(std::fs::metadata(&wd).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(
        drain(&mut rx),
        [
            TurnEvent::TextDelta("Je regarde.".into()),
            TurnEvent::ToolCallStarted("system_info".into()),
            TurnEvent::TextDelta("\n\nTout va bien.".into()),
        ]
    );
    // Configuration MCP écrite (contenu exact, 0600) et jamais écrasée ensuite.
    let mcp = env.dir.path().join("home/.config/osmose/claude-mcp.json");
    let v: Value = serde_json::from_slice(&std::fs::read(&mcp).unwrap()).unwrap();
    assert_eq!(v, json!({"mcpServers": {"osmose": {"command": "/usr/bin/osmose-mcp", "args": []}}}));
    assert_eq!(std::fs::metadata(&mcp).unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::write(&mcp, "{\"mcpServers\":{}}").unwrap();
    env.cc.run_external("Encore", "", Some(SESSION), &tx).await.unwrap();
    assert_eq!(std::fs::read_to_string(&mcp).unwrap(), "{\"mcpServers\":{}}");
    // Sans instructions : le fichier partagé, tel quel.
    let mut expected = expected_args(&env, &env.shared());
    expected.extend(["--resume".to_string(), SESSION.to_string()]);
    assert_eq!(env.argv(), expected);
    assert_eq!(env.read("stdin"), "Encore");
    // La version n'est vérifiée qu'une fois.
    assert_eq!(env.read("version-calls").lines().count(), 1);
}

/// Ni le prompt ni les instructions (profil, faits mémorisés) ne doivent apparaître sur la ligne de
/// commande : `/proc/<pid>/cmdline` est lisible par tous les utilisateurs locaux.
#[tokio::test]
async fn personal_data_never_reaches_the_command_line() {
    let env = Env::new();
    env.transcript(&ok_transcript());
    let (tx, _rx) = mpsc::unbounded_channel();
    let prompt = "-mon mot de passe bancaire est Zorglub42";
    let facts = "User facts: needs large text";
    env.cc.run_external(prompt, facts, Some(SESSION), &tx).await.unwrap();
    let cmdline = env.read("cmdline");
    assert!(cmdline.contains("--system-prompt-snapshot off"), "{cmdline}");
    for secret in ["mot de passe", "Zorglub42", "large text", "User facts"] {
        assert!(!cmdline.contains(secret), "« {secret} » visible dans {cmdline}");
        assert!(!env.argv().iter().any(|a| a.contains(secret)));
    }
    // Une demande commençant par « - » arrive intacte (elle n'est plus un argument).
    assert_eq!(env.read("stdin"), prompt);
    assert_eq!(env.read("system-prompt"), format!("{}\n\n{facts}\n", SHARED_PROMPT.trim_end()));
    // Copie privée : 0600 dans un dossier 0700, supprimée à la fin de la requête.
    assert_eq!(env.read("system-prompt-mode").trim(), "600");
    let dir = env.dir.path().join("run/osmose/claude");
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    let argv = env.argv();
    assert!(!Path::new(&argv[12]).exists(), "le fichier privé doit être supprimé");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

/// Conversation reprise : le prompt système est reconstruit à chaque requête
/// (`--system-prompt-snapshot off`), donc les instructions à jour lui parviennent.
#[tokio::test]
async fn resumed_conversation_receives_updated_instructions() {
    let env = Env::new();
    env.transcript(&ok_transcript());
    let (tx, _rx) = mpsc::unbounded_channel();
    env.cc.run_external("Bonjour", "Theme: light", None, &tx).await.unwrap();
    assert!(env.read("system-prompt").ends_with("Theme: light\n"));
    env.cc.run_external("Et maintenant ?", "Theme: dark", Some(SESSION), &tx).await.unwrap();
    let argv = env.argv();
    assert_eq!(argv[13..], ["--system-prompt-snapshot", "off", "--resume", SESSION]);
    assert!(env.read("system-prompt").ends_with("Theme: dark\n"));
}

#[tokio::test]
async fn outdated_or_incomplete_installation_is_reported() {
    let env = Env::new();
    env.transcript(&ok_transcript());
    let (tx, _rx) = mpsc::unbounded_channel();
    std::fs::write(env.dir.path().join("bin/version"), "2.1.256 (Claude Code)\n").unwrap();
    let e = env.cc.run_external("Bonjour", "", None, &tx).await.unwrap_err();
    assert!(
        matches!(&e, AiError::Unavailable(m) if m.contains("2.1.256") && m.contains("2.1.257") && m.contains("claude update")),
        "{e:?}"
    );
    assert!(!env.dir.path().join("bin/argv").exists(), "la requête ne doit pas être lancée");
    // Mise à jour : nouvelle vérification (un refus n'est pas mémorisé).
    std::fs::write(env.dir.path().join("bin/version"), "2.1.300 (Claude Code)\n").unwrap();
    env.cc.run_external("Bonjour", "", None, &tx).await.unwrap();
    assert_eq!(env.read("version-calls").lines().count(), 2);
    // Prompt système du paquet absent : erreur claire, rien n'est lancé.
    std::fs::remove_file(env.dir.path().join("bin/argv")).unwrap();
    std::fs::remove_file(env.shared()).unwrap();
    for instructions in ["", "Profil"] {
        let e = env.cc.run_external("Bonjour", instructions, None, &tx).await.unwrap_err();
        assert!(matches!(&e, AiError::Unavailable(m) if m.contains("claude-system.md")), "{e:?}");
    }
    assert!(!env.dir.path().join("bin/argv").exists());
    // Demande trop longue : refusée avant tout lancement.
    let long = "a".repeat(MAX_PROMPT_BYTES + 1);
    assert!(matches!(env.cc.run_external(&long, "", None, &tx).await, Err(AiError::Rejected(_))));
}

#[tokio::test]
async fn invalid_session_and_empty_prompt_are_rejected_before_spawn() {
    let env = Env::new();
    env.transcript(&ok_transcript());
    let (tx, _rx) = mpsc::unbounded_channel();
    assert!(matches!(env.cc.run_external("Bonjour", "", Some("x; rm -rf ~"), &tx).await, Err(AiError::Rejected(_))));
    assert!(matches!(env.cc.run_external("  ", "", None, &tx).await, Err(AiError::Rejected(_))));
    assert!(!env.dir.path().join("bin/argv").exists());
}

#[tokio::test]
async fn result_errors_are_mapped() {
    let env = Env::new();
    let (tx, _rx) = mpsc::unbounded_channel();
    env.transcript(&[json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "errors": ["boom"], "session_id": SESSION})]);
    let e = env.cc.run_external("x", "", None, &tx).await.unwrap_err();
    assert!(
        matches!(&e, AiError::Unavailable(m) if m.contains("boom") && m.contains("error_during_execution")),
        "{e:?}"
    );
    env.transcript(&[json!({"type": "result", "subtype": "success", "is_error": true, "result": "Invalid API key · Please run /login"})]);
    assert!(matches!(env.cc.run_external("x", "", None, &tx).await, Err(AiError::ReauthRequired(_))));
    env.transcript(&[json!({"type": "result", "subtype": "error_max_turns", "is_error": true})]);
    assert!(matches!(env.cc.run_external("x", "", None, &tx).await, Err(AiError::Rejected(_))));
    // Pas de ligne `result` : échec.
    env.transcript(&[json!({"type": "system", "subtype": "init", "session_id": SESSION})]);
    assert!(matches!(env.cc.run_external("x", "", None, &tx).await, Err(AiError::Unavailable(_))));
}

#[tokio::test]
async fn status_login_logout() {
    let env = Env::new();
    let st = env.cc.status().await;
    assert!(!st.linked);
    assert_eq!(st.provider, Some(ProviderKind::ClaudeSubscription));
    let ch = env.cc.start_login().await.unwrap();
    assert_eq!(ch.terminal_command.unwrap(), [env.program().to_string_lossy().as_ref(), "auth", "login"]);
    assert!(!ch.accepts_callback_paste);
    assert!(matches!(env.cc.complete_login("x").await, Err(AiError::Unsupported(_))));

    std::fs::write(env.dir.path().join("bin/logged-in"), "").unwrap();
    let mut rx = env.cc.status_watch();
    let st = env.cc.status().await;
    assert!(st.linked);
    assert_eq!(st.account_label.as_deref(), Some("Abonnement Claude"));
    assert!(rx.has_changed().unwrap() && rx.borrow_and_update().linked);

    let st = env.cc.logout().await.unwrap();
    assert!(!st.linked);
    assert!(!env.dir.path().join("bin/logged-in").exists());
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = TurnRequest {
        instructions: String::new(),
        messages: Vec::new(),
        tools: Vec::new(),
        effort: Default::default(),
    };
    assert!(matches!(env.cc.turn(&req, &tx).await, Err(AiError::Unsupported(_))));
}

#[tokio::test]
async fn missing_program_offers_install() {
    let dir = tempfile::tempdir().unwrap();
    let cc = ClaudeCode::with_config(
        AiSettings::default(),
        Env::config(dir.path(), Some(dir.path().join("vide").into_os_string())),
    );
    assert!(cc.locate().is_none());
    let ch = cc.start_login().await.unwrap();
    assert_eq!(ch.terminal_command.unwrap(), ["/usr/bin/osm", "claude", "install"]);
    let st = cc.status().await;
    assert!(!st.linked);
    assert!(st.detail.unwrap().contains("osm claude install"));
    let (tx, _rx) = mpsc::unbounded_channel();
    let e = cc.run_external("Bonjour", "", None, &tx).await.unwrap_err();
    assert!(e.to_string().contains("osm claude install"));

    // Installation native : ~/.local/bin/claude, même hors du PATH.
    let local = dir.path().join("home/.local/bin");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("claude"), FAKE).unwrap();
    std::fs::set_permissions(local.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(cc.locate(), Some(local.join("claude")));
}

fn is_dead(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        // Champ d'état après le nom entre parenthèses : Z = zombie (terminé, non encore récupéré).
        Ok(s) => s.rsplit_once(')').map(|(_, rest)| rest.trim_start().starts_with('Z')).unwrap_or(true),
    }
}

#[tokio::test]
async fn abandoned_request_kills_the_process_group() {
    let env = Env::new();
    env.transcript(&[json!({"type": "system", "subtype": "init", "session_id": SESSION})]);
    std::fs::write(env.dir.path().join("bin/hang"), "").unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let r = tokio::time::timeout(Duration::from_millis(1500), env.cc.run_external("x", "", None, &tx)).await;
    assert!(r.is_err(), "la requête aurait dû rester bloquée");
    let pid: i32 = std::fs::read_to_string(env.dir.path().join("bin/sleep_pid")).unwrap().trim().parse().unwrap();
    let mut dead = false;
    for _ in 0..100 {
        if is_dead(pid) {
            dead = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(dead, "le processus enfant de « claude » doit être arrêté");
}
