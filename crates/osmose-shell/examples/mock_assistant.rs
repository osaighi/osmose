//! Agent factice `org.osmose.Assistant1` pour vérifier le rendu d'osmose-shell sur un bus de
//! session privé (Xvfb + `dbus-run-session`). Aucune IA, aucun réseau, aucune action réelle.
//!
//! Variables : `MOCK_LINKED=1` (compte déjà relié), `MOCK_PROVIDER=<fournisseur>` (compte
//! relié, `chatgpt` par défaut, aussi après `CompleteLogin`), `MOCK_ONBOARDED=1` (accueil
//! terminé), `MOCK_THEME=dark`, `MOCK_CLAUDE_LOGIN_DELAY_MS=<ms>` (réponse tardive de
//! `StartLogin` pour Claude : course entre deux choix de compte), `MOCK_ONBOARDING_PROPOSAL=1`
//! (l'accueil propose une action et attend la réponse : requête longue), `MOCK_USAGE_LIMIT=1`
//! (chaque demande de l'assistant échoue sur la limite d'utilisation).
//!
//! Comportement de `Ask` : texte en flux, ligne d'activité, puis une proposition d'action
//! (origine `shell`) qui attend `Confirm`. Un message contenant « portable » produit, après
//! accord, une configuration WireGuard **factice** envoyée par `user_only`. Un message
//! contenant « limite » échoue comme osmosed sur une limite d'utilisation : `Failed` avec le
//! texte exact d'`AiError::UsageLimit` (ChatGPT : `subscription_sharing_usage_limit_exceeded`,
//! arrivé après le début du flux). `CompleteLogin` relie le compte (`LinkChanged`), comme une
//! connexion ChatGPT réussie.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use osmose_proto::assistant::{LinkStatus, LoginChallenge, ProposalOrigin, ProviderKind, ToolProposal};
use osmose_proto::dbus::{ASSISTANT_BUS_NAME, ASSISTANT_PATH};
use osmose_proto::profile::{Profile, Theme};
use serde_json::json;
use tokio::sync::{Mutex, oneshot};
use zbus::object_server::SignalEmitter;

struct Inner {
    link: Mutex<LinkStatus>,
    profile: Mutex<Profile>,
    next: AtomicU64,
    waiting: Mutex<HashMap<String, oneshot::Sender<bool>>>,
}

#[derive(Clone)]
struct Mock(Arc<Inner>);

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v == "1")
}

fn linked_status() -> LinkStatus {
    let provider = std::env::var("MOCK_PROVIDER").ok().and_then(|p| ProviderKind::parse(&p));
    LinkStatus {
        linked: true,
        provider: Some(provider.unwrap_or(ProviderKind::Chatgpt)),
        account_label: Some("c***@example.com".into()),
        detail: None,
    }
}

/// Texte de `Failed` d'osmosed pour `AiError::UsageLimit` (osmose-ai : `Display` de l'erreur et
/// message de `subscription_sharing_usage_limit_exceeded`).
const USAGE_LIMIT_FAILURE: &str = "Limite d'utilisation atteinte : la limite d'utilisation de votre forfait ChatGPT pour \
     Osmose est atteinte. Consultez https://chatgpt.com/settings/usage pour voir votre utilisation et gérer l'accès.";

async fn stream(em: &SignalEmitter<'static>, rid: &str, text: &str) {
    for (i, word) in text.split(' ').enumerate() {
        let chunk = if i == 0 { word.to_string() } else { format!(" {word}") };
        let _ = Mock::delta(em, rid, &chunk).await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

impl Mock {
    async fn proposal(
        &self,
        em: &SignalEmitter<'static>,
        rid: &str,
        origin: ProposalOrigin,
        tool: &str,
        invocation: serde_json::Value,
        summary: &str,
    ) -> bool {
        let n = self.0.next.fetch_add(1, Ordering::Relaxed);
        let pid = format!("p{n}");
        let (tx, rx) = oneshot::channel();
        self.0.waiting.lock().await.insert(pid.clone(), tx);
        let p = ToolProposal {
            request_id: rid.into(),
            proposal_id: pid,
            origin,
            tool: tool.into(),
            invocation,
            summary_fr: summary.into(),
        };
        let _ = Mock::tool_proposal(em, rid, &serde_json::to_string(&p).unwrap_or_default()).await;
        tokio::time::timeout(Duration::from_secs(300), rx).await.ok().and_then(|r| r.ok()).unwrap_or(false)
    }

    async fn script(
        self,
        em: SignalEmitter<'static>,
        rid: String,
        conversation: String,
        prompt: String,
        origin: ProposalOrigin,
    ) {
        tokio::time::sleep(Duration::from_millis(300)).await;
        if conversation == "onboarding" {
            stream(
                &em,
                &rid,
                "Bonjour et bienvenue sur Osmose ! Je vais vous poser trois questions rapides. \
                Pour commencer : utiliserez-vous surtout ce bureau pour la bureautique, le développement \
                ou autre chose ?",
            )
            .await;
            if env_flag("MOCK_ONBOARDING_PROPOSAL") {
                let ok = self
                    .proposal(
                        &em,
                        &rid,
                        origin,
                        "install_package",
                        json!({"broker": {"action": "apt_install", "packages": ["pinta"]}}),
                        "Installer le logiciel « Pinta » (éditeur d'images, 4 Mo)",
                    )
                    .await;
                eprintln!("mock-assistant : proposition d'accueil -> {ok}");
            }
            let _ = Mock::done(&em, &rid, "").await;
            return;
        }
        if let Some(app_id) = conversation.strip_prefix("wine-") {
            // Diagnostic d'osmose-winrun : proposition de correctif sans exécution réelle.
            let _ = Mock::tool_activity(&em, &rid, "Lecture du journal Wine").await;
            stream(&em, &rid, "Le programme a planté sur un accès mémoire invalide.").await;
            let ok = self
                .proposal(
                    &em,
                    &rid,
                    origin,
                    "apply_wine_fix",
                    json!({"broker": {"action": "wine_fix_apply", "app_id": app_id,
                    "fix": {"kind": "windows_version", "version": "win7"}}}),
                    &format!("Appliquer un correctif Wine à « {app_id} » : se présenter comme Windows 7"),
                )
                .await;
            let text = if ok {
                "J'ai appliqué le correctif (Windows 7). Relancez le programme."
            } else {
                "D'accord, je ne change rien. Le journal reste disponible."
            };
            let _ = Mock::done(&em, &rid, text).await;
            return;
        }
        if env_flag("MOCK_USAGE_LIMIT") || prompt.contains("limite") {
            // L'erreur peut arriver après le début du flux (`response.failed`).
            stream(&em, &rid, "Je regarde cela…").await;
            let _ = Mock::failed(&em, &rid, USAGE_LIMIT_FAILURE).await;
            return;
        }
        let _ = Mock::tool_activity(&em, &rid, "Recherche dans les paquets Debian…").await;
        if prompt.contains("portable") {
            stream(&em, &rid, "Je peux ajouter votre portable à l'accès distant sécurisé (WireGuard).").await;
            let ok = self
                .proposal(
                    &em,
                    &rid,
                    origin,
                    "add_remote_device",
                    json!({"broker": {"action": "wireguard_add_peer", "name": "portable"}}),
                    "Ajouter l'appareil « portable » à l'accès distant (WireGuard)",
                )
                .await;
            if ok {
                let payload = json!({
                    "filename": "osmose-portable.conf",
                    "config": "[Interface]\n# CONFIGURATION FACTICE DE TEST\nPrivateKey = TEST-NOT-A-REAL-KEY-000000000000000000000=\nAddress = 10.66.0.2/32\n\n[Peer]\nPublicKey = TEST-NOT-A-REAL-KEY-111111111111111111111=\nEndpoint = 203.0.113.10:51820\nAllowedIPs = 10.66.0.1/32\n",
                });
                let _ = Mock::user_only(&em, &rid, &payload.to_string()).await;
                let _ = Mock::done(&em, &rid, "Votre portable est ajouté. Importez le fichier dans WireGuard.").await;
            } else {
                let _ = Mock::done(&em, &rid, "D'accord, je n'ajoute rien.").await;
            }
            return;
        }
        stream(
            &em,
            &rid,
            "Pour retoucher des images simplement, je vous propose Pinta : léger (4 Mo), \
            en français, et suffisant pour recadrer, redimensionner et annoter.",
        )
        .await;
        let ok = self
            .proposal(
                &em,
                &rid,
                origin,
                "install_package",
                json!({"broker": {"action": "apt_install", "packages": ["pinta"]}}),
                "Installer le logiciel « Pinta » (éditeur d'images, 4 Mo)",
            )
            .await;
        if ok {
            let _ = Mock::tool_activity(&em, &rid, "Installation de pinta terminée").await;
            let _ = Mock::done(&em, &rid, "C'est installé : Pinta est dans le menu Graphisme.").await;
        } else {
            let _ = Mock::done(&em, &rid, "Très bien, je n'installe rien.").await;
        }
    }
}

#[zbus::interface(name = "org.osmose.Assistant1")]
impl Mock {
    async fn link_status(&self) -> String {
        serde_json::to_string(&*self.0.link.lock().await).unwrap_or_default()
    }

    async fn start_login(&self, provider: &str) -> zbus::fdo::Result<String> {
        let p = ProviderKind::parse(provider).ok_or_else(|| zbus::fdo::Error::InvalidArgs("fournisseur".into()))?;
        let delay = std::env::var("MOCK_CLAUDE_LOGIN_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok());
        if let Some(ms) = delay.filter(|_| matches!(p, ProviderKind::ClaudeSubscription | ProviderKind::ClaudeConsole))
        {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        eprintln!("mock-assistant : StartLogin {provider}");
        let c = match p {
            ProviderKind::Chatgpt => LoginChallenge {
                provider: Some(p),
                authorize_url: Some(
                    // Forme du flux open source (valeurs factices).
                    "https://auth.openai.com/api/accounts/authorize?client_id=dynamic_agent_client\
                     &agent_name_hint=Osmose&ext_agent_host_id=urn%3Auuid%3A00000000-0000-4000-8000-000000000000\
                     &response_type=code&redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback\
                     &scope=openid%20profile%20email%20offline_access%20resource.invoke%20chatgpt.tokens.use.direct\
                     &resource=https%3A%2F%2Fapi.openai.com%2Fv1&state=TESTSTATE&nonce=TESTNONCE\
                     &code_challenge_method=S256&code_challenge=TESTCHALLENGE"
                        .into(),
                ),
                callback_port: Some(1455),
                accepts_callback_paste: true,
                terminal_command: None,
                instructions_fr: "Connectez-vous avec votre compte ChatGPT.".into(),
            },
            ProviderKind::ClaudeSubscription | ProviderKind::ClaudeConsole => LoginChallenge {
                provider: Some(p),
                terminal_command: Some(vec!["claude".into(), "/login".into()]),
                instructions_fr: "Suivez les instructions de Claude Code dans le terminal.".into(),
                ..Default::default()
            },
            _ => LoginChallenge {
                provider: Some(p),
                instructions_fr: "Collez votre clé API.".into(),
                ..Default::default()
            },
        };
        Ok(serde_json::to_string(&c).unwrap_or_default())
    }

    async fn complete_login(
        &self,
        _provider: &str,
        _input: &str,
        #[zbus(signal_emitter)] em: SignalEmitter<'_>,
    ) -> String {
        let l = linked_status();
        *self.0.link.lock().await = l.clone();
        let json = serde_json::to_string(&l).unwrap_or_default();
        let _ = Mock::link_changed(&em, &json).await;
        json
    }

    async fn logout(&self, _provider: &str) -> String {
        let l = LinkStatus::default();
        *self.0.link.lock().await = l.clone();
        serde_json::to_string(&l).unwrap_or_default()
    }

    async fn set_active_provider(&self, _provider: &str) -> String {
        serde_json::to_string(&*self.0.link.lock().await).unwrap_or_default()
    }

    async fn ask(
        &self,
        conversation_id: &str,
        prompt: &str,
        client: &str,
        #[zbus(signal_emitter)] em: SignalEmitter<'_>,
    ) -> String {
        let n = self.0.next.fetch_add(1, Ordering::Relaxed);
        let rid = format!("r{n}");
        eprintln!("mock-assistant : Ask {conversation_id} ({} octets, client {client}) -> {rid}", prompt.len());
        if let Some(path) = std::env::var_os("MOCK_DUMP") {
            let _ = std::fs::write(path, prompt);
        }
        let origin = if client == "cli" { ProposalOrigin::Cli } else { ProposalOrigin::Shell };
        tokio::spawn(self.clone().script(em.into_owned(), rid.clone(), conversation_id.into(), prompt.into(), origin));
        rid
    }

    async fn confirm(&self, _request_id: &str, proposal_id: &str, approved: bool) -> zbus::fdo::Result<()> {
        match self.0.waiting.lock().await.remove(proposal_id) {
            Some(tx) => {
                let _ = tx.send(approved);
                Ok(())
            }
            None => Err(zbus::fdo::Error::Failed("proposition inconnue ou expirée".into())),
        }
    }

    async fn cancel(&self, _request_id: &str) {}

    async fn reset_conversation(&self, _conversation_id: &str) {}

    async fn request_confirmation(
        &self,
        tool: &str,
        invocation_json: &str,
        #[zbus(signal_emitter)] em: SignalEmitter<'_>,
    ) -> String {
        let n = self.0.next.fetch_add(1, Ordering::Relaxed);
        let rid = format!("external-{n}");
        let invocation = serde_json::from_str(invocation_json).unwrap_or(serde_json::Value::Null);
        let em = em.into_owned();
        let ok = self
            .proposal(
                &em,
                &rid,
                ProposalOrigin::External,
                tool,
                invocation,
                "Installer Wine pour lancer les programmes Windows (environ 1 Go)",
            )
            .await;
        if ok { format!("token-{n}") } else { String::new() }
    }

    async fn execute_tool(&self, _invocation_json: &str, _token: &str) -> String {
        json!({"ok": false, "message": "Agent factice : aucune action réelle."}).to_string()
    }

    async fn get_profile(&self) -> String {
        serde_json::to_string(&*self.0.profile.lock().await).unwrap_or_default()
    }

    async fn set_profile(&self, profile_json: &str) -> zbus::fdo::Result<()> {
        let p: Profile =
            serde_json::from_str(profile_json).map_err(|_| zbus::fdo::Error::InvalidArgs("profil".into()))?;
        *self.0.profile.lock().await = p;
        Ok(())
    }

    #[zbus(signal)]
    async fn delta(em: &SignalEmitter<'_>, request_id: &str, text: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn tool_proposal(em: &SignalEmitter<'_>, request_id: &str, proposal_json: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn tool_activity(em: &SignalEmitter<'_>, request_id: &str, summary: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn user_only(em: &SignalEmitter<'_>, request_id: &str, payload_json: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn done(em: &SignalEmitter<'_>, request_id: &str, final_text: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn failed(em: &SignalEmitter<'_>, request_id: &str, message: &str) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn link_changed(em: &SignalEmitter<'_>, status_json: &str) -> zbus::Result<()>;
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> zbus::Result<()> {
    let profile = Profile {
        onboarded: env_flag("MOCK_ONBOARDED"),
        theme: if std::env::var("MOCK_THEME").is_ok_and(|t| t == "dark") { Theme::Dark } else { Theme::Light },
        ..Profile::default()
    };
    let link = if env_flag("MOCK_LINKED") { linked_status() } else { LinkStatus::default() };
    let mock = Mock(Arc::new(Inner {
        link: Mutex::new(link),
        profile: Mutex::new(profile),
        next: AtomicU64::new(1),
        waiting: Mutex::new(HashMap::new()),
    }));
    let _conn =
        zbus::connection::Builder::session().name(ASSISTANT_BUS_NAME).serve_at(ASSISTANT_PATH, mock).build().await?;
    eprintln!("mock-assistant : prêt sur le bus de session");
    std::future::pending::<()>().await;
    Ok(())
}
