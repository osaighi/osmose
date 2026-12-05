//! Logique d'un appel d'outil, indépendante du transport MCP.
//!
//! Chaîne : nom + arguments du modèle → `parse_tool_call` (typage strict + validation) →
//! confirmation (osmosed, ou à défaut le terminal de l'utilisateur) → exécution (osmosed,
//! ou à défaut directement le broker pour les actions système). Le modèle ne reçoit jamais
//! que `ActionResult::for_model()` : les données `user_only` (clés privées…) ne sortent pas.

use osmose_proto::broker::{ActionResult, BrokerAction};
use osmose_proto::tools::{ToolInvocation, parse_tool_call};
use serde_json::Value;

use crate::backend::{AssistantApi, BackendError, BrokerApi};
use crate::tty::{Terminal, TtyAnswer};

/// Résultat d'un appel d'outil, prêt à être renvoyé au modèle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Blocs de texte (le premier est le résultat principal).
    pub texts: Vec<String>,
    /// `true` : l'outil a échoué ou a été refusé par le système (`isError` MCP).
    pub is_error: bool,
}

impl Outcome {
    fn error(text: impl Into<String>) -> Self {
        Self { texts: vec![text.into()], is_error: true }
    }

    /// Refus de l'utilisateur : ce n'est pas une erreur de l'outil, le modèle doit simplement
    /// en prendre acte.
    fn declined(summary: &str) -> Self {
        Self {
            texts: vec![format!(
                "L'utilisateur a refusé cette action (« {summary} »). Elle n'a pas été exécutée ; \
                 ne la relancez pas sans nouvelle demande de sa part."
            )],
            is_error: false,
        }
    }

    fn from_result(r: &ActionResult) -> Self {
        Self { texts: vec![r.for_model().to_string()], is_error: !r.ok }
    }
}

const OSMOSED_DOWN_LOCAL: &str = "Action impossible : le service Osmose de la session (osmosed) ne répond pas. \
Cette action s'exécute dans la session de l'utilisateur et ne peut pas passer outre ; \
demandez-lui de redémarrer sa session ou d'ouvrir l'interface Osmose.";

const NO_CONFIRMATION_CHANNEL: &str = "Confirmation impossible : le service Osmose de la session (osmosed) ne répond pas \
et aucun terminal n'est disponible pour demander l'accord de l'utilisateur. L'action n'a pas été exécutée.";

const BROKER_DOWN: &str = "Le service système d'Osmose (osmose-broker) est injoignable. L'action n'a pas été exécutée.";

/// Message quand l'issue d'une action est inconnue (pas de réponse après envoi).
fn unknown_outcome(service: &str) -> String {
    format!(
        "{service} n'a pas répondu à temps : l'action a peut-être été exécutée. \
         Vérifiez l'état du système avant de la relancer."
    )
}

/// Note (anglais, pour le modèle) quand une configuration privée n'a pas pu être affichée.
const USER_ONLY_NOT_SHOWN: &str = "Note: this result included private data for the user only (for example a \
WireGuard configuration). It could not be displayed to the user. Ask the user to open the Osmose interface \
to revoke and re-add the device.";

/// Moteur d'appel d'outils.
pub struct Engine<A, B, T> {
    assistant: A,
    broker: B,
    tty: T,
}

impl<A: AssistantApi, B: BrokerApi, T: Terminal> Engine<A, B, T> {
    pub fn new(assistant: A, broker: B, tty: T) -> Self {
        Self { assistant, broker, tty }
    }

    /// Traite un appel `tools/call`.
    pub async fn call(&self, name: &str, args: Option<serde_json::Map<String, Value>>) -> Outcome {
        let args = Value::Object(args.unwrap_or_default());
        let inv = match parse_tool_call(name, &args) {
            Ok(i) => i,
            Err(e) => return Outcome::error(format!("Appel refusé : {}", e.0)),
        };
        let inv_json = match serde_json::to_string(&inv) {
            Ok(s) => s,
            Err(e) => {
                return Outcome::error(format!("Appel refusé : sérialisation impossible ({e})."));
            }
        };
        let summary = inv.summary_fr();

        let mut token = String::new();
        let mut tty_confirmed = false;
        if inv.needs_confirmation() {
            match self.assistant.request_confirmation(name, &inv_json).await {
                Ok(t) if t.is_empty() => return Outcome::declined(&summary),
                Ok(t) => token = t,
                Err(BackendError::Unreachable(_)) => {
                    if matches!(inv, ToolInvocation::Local(_)) {
                        return Outcome::error(OSMOSED_DOWN_LOCAL);
                    }
                    match self.tty.confirm(&summary).await {
                        TtyAnswer::Yes => tty_confirmed = true,
                        TtyAnswer::No => return Outcome::declined(&summary),
                        TtyAnswer::Unavailable => return Outcome::error(NO_CONFIRMATION_CHANNEL),
                    }
                }
                Err(BackendError::Failed(m) | BackendError::Unknown(m)) => {
                    return Outcome::error(format!(
                        "La demande de confirmation a échoué : {m}. L'action n'a pas été exécutée."
                    ));
                }
            }
        }

        if !tty_confirmed {
            match self.assistant.execute_tool(&inv_json, &token).await {
                Ok(json) => {
                    return parse_result(&json).map_or_else(Outcome::error, |r| Outcome::from_result(&r));
                }
                Err(BackendError::Failed(m)) => {
                    return Outcome::error(format!("L'action a échoué : {m}"));
                }
                // Surtout pas de seconde exécution via le broker.
                Err(BackendError::Unknown(_)) => {
                    return Outcome::error(unknown_outcome("Le service Osmose de la session (osmosed)"));
                }
                Err(BackendError::Unreachable(_)) => {}
            }
        }

        // osmosed injoignable : seules les actions système peuvent passer directement par le broker
        // (qui revérifie tout et applique polkit).
        let action = match inv {
            ToolInvocation::Local(_) => return Outcome::error(OSMOSED_DOWN_LOCAL),
            ToolInvocation::Broker(a) => a,
        };
        if action.is_mutating() && !tty_confirmed {
            // Confirmée par osmosed, qui a disparu avant l'exécution : le jeton ne vaut rien pour
            // le broker, on redemande à l'utilisateur.
            match self.tty.confirm(&summary).await {
                TtyAnswer::Yes => tty_confirmed = true,
                TtyAnswer::No => return Outcome::declined(&summary),
                TtyAnswer::Unavailable => return Outcome::error(NO_CONFIRMATION_CHANNEL),
            }
        }
        self.execute_direct(&action, tty_confirmed).await
    }

    async fn execute_direct(&self, action: &BrokerAction, tty_confirmed: bool) -> Outcome {
        let action_json = match serde_json::to_string(action) {
            Ok(s) => s,
            Err(e) => {
                return Outcome::error(format!("Appel refusé : sérialisation impossible ({e})."));
            }
        };
        let json = match self.broker.execute(&action_json).await {
            Ok(j) => j,
            Err(BackendError::Unreachable(_)) => return Outcome::error(BROKER_DOWN),
            Err(BackendError::Unknown(_)) => {
                return Outcome::error(unknown_outcome("Le service système d'Osmose (osmose-broker)"));
            }
            Err(BackendError::Failed(m)) => {
                return Outcome::error(format!("L'action a échoué : {m}"));
            }
        };
        let result = match parse_result(&json) {
            Ok(r) => r,
            Err(m) => return Outcome::error(m),
        };
        let mut out = Outcome::from_result(&result);
        if let Some(private) = &result.user_only {
            let shown = tty_confirmed && self.tty.show_user_only(private).await;
            if !shown {
                out.texts.push(USER_ONLY_NOT_SHOWN.to_string());
            }
        }
        out
    }
}

fn parse_result(json: &str) -> Result<ActionResult, String> {
    serde_json::from_str(json)
        .map_err(|_| "Réponse illisible du service Osmose ; l'issue de l'action est inconnue.".into())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    struct FakeAssistant {
        confirm: Result<String, BackendError>,
        exec: Result<String, BackendError>,
        confirms: Mutex<Vec<(String, String)>>,
        execs: Mutex<Vec<(String, String)>>,
    }

    impl FakeAssistant {
        fn new(confirm: Result<&str, BackendError>, exec: Result<String, BackendError>) -> Self {
            Self { confirm: confirm.map(str::to_string), exec, confirms: Mutex::default(), execs: Mutex::default() }
        }
        fn down() -> Self {
            Self::new(Err(BackendError::Unreachable("down".into())), Err(BackendError::Unreachable("down".into())))
        }
    }

    impl AssistantApi for FakeAssistant {
        async fn request_confirmation(&self, tool: &str, inv: &str) -> Result<String, BackendError> {
            self.confirms.lock().unwrap().push((tool.into(), inv.into()));
            self.confirm.clone()
        }
        async fn execute_tool(&self, inv: &str, token: &str) -> Result<String, BackendError> {
            self.execs.lock().unwrap().push((inv.into(), token.into()));
            self.exec.clone()
        }
    }

    struct FakeBroker {
        result: Result<String, BackendError>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeBroker {
        fn new(result: Result<String, BackendError>) -> Self {
            Self { result, calls: Mutex::default() }
        }
    }

    impl BrokerApi for FakeBroker {
        async fn execute(&self, action_json: &str) -> Result<String, BackendError> {
            self.calls.lock().unwrap().push(action_json.into());
            self.result.clone()
        }
    }

    struct FakeTty {
        answer: TtyAnswer,
        can_show: bool,
        prompts: Mutex<Vec<String>>,
        shown: Mutex<Vec<Value>>,
    }

    impl FakeTty {
        fn new(answer: TtyAnswer) -> Self {
            Self { answer, can_show: true, prompts: Mutex::default(), shown: Mutex::default() }
        }
    }

    impl Terminal for FakeTty {
        async fn confirm(&self, summary: &str) -> TtyAnswer {
            self.prompts.lock().unwrap().push(summary.into());
            self.answer
        }
        async fn show_user_only(&self, payload: &Value) -> bool {
            self.shown.lock().unwrap().push(payload.clone());
            self.can_show
        }
    }

    fn ok_json(msg: &str) -> String {
        serde_json::to_string(&ActionResult::ok(msg)).unwrap()
    }

    fn secret_result() -> String {
        let mut r = ActionResult::ok("Appareil « tel » ajouté.");
        r.data = Some(json!({ "name": "tel", "ip": "10.77.0.2" }));
        r.user_only = Some(json!({
            "filename": "osmose-tel.conf",
            "config": "[Interface]\nPrivateKey = SECRETSECRETSECRETSECRETSECRETSECRETSECRET=\n",
            "qr_utf8": "QR",
            "qr_svg": "<svg/>"
        }));
        serde_json::to_string(&r).unwrap()
    }

    fn args(v: Value) -> Option<serde_json::Map<String, Value>> {
        v.as_object().cloned()
    }

    fn engine(a: FakeAssistant, b: FakeBroker, t: FakeTty) -> Engine<FakeAssistant, FakeBroker, FakeTty> {
        Engine::new(a, b, t)
    }

    #[tokio::test]
    async fn read_only_tool_needs_no_confirmation() {
        let e = engine(
            FakeAssistant::new(Ok("unused"), Ok(ok_json("Aucun service en échec."))),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("failed_units", None).await;
        assert!(!out.is_error);
        assert!(out.texts[0].contains("Aucun service en échec."));
        assert!(e.assistant.confirms.lock().unwrap().is_empty());
        let execs = e.assistant.execs.lock().unwrap();
        assert_eq!(execs.len(), 1);
        assert_eq!(execs[0].1, "");
        let inv: ToolInvocation = serde_json::from_str(&execs[0].0).unwrap();
        assert_eq!(inv, ToolInvocation::Broker(BrokerAction::FailedUnits {}));
        assert!(e.broker.calls.lock().unwrap().is_empty());
        assert!(e.tty.prompts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn mutating_tool_uses_osmosed_token() {
        let e = engine(
            FakeAssistant::new(Ok("jeton-1"), Ok(ok_json("GIMP est installé."))),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("install_packages", args(json!({ "packages": ["gimp"] }))).await;
        assert!(!out.is_error, "{out:?}");
        let confirms = e.assistant.confirms.lock().unwrap();
        assert_eq!(confirms.len(), 1);
        assert_eq!(confirms[0].0, "install_packages");
        let inv: ToolInvocation = serde_json::from_str(&confirms[0].1).unwrap();
        assert_eq!(inv, ToolInvocation::Broker(BrokerAction::PackagesInstall { packages: vec!["gimp".into()] }));
        let execs = e.assistant.execs.lock().unwrap();
        assert_eq!(execs[0], (confirms[0].1.clone(), "jeton-1".to_string()));
        assert!(e.broker.calls.lock().unwrap().is_empty());
        assert!(e.tty.prompts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn declined_is_not_an_error_and_nothing_runs() {
        let e = engine(
            FakeAssistant::new(Ok(""), Ok(ok_json("ne doit pas arriver"))),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("remove_packages", args(json!({ "packages": ["gimp"] }))).await;
        assert!(!out.is_error);
        assert!(out.texts[0].contains("L'utilisateur a refusé"), "{out:?}");
        assert!(e.assistant.execs.lock().unwrap().is_empty());
        assert!(e.broker.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn user_only_never_reaches_the_model() {
        let e = engine(
            FakeAssistant::new(Ok("jeton"), Ok(secret_result())),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("remote_add_device", args(json!({ "name": "tel" }))).await;
        assert!(!out.is_error);
        let all = out.texts.join("\n");
        assert!(!all.contains("SECRET") && !all.contains("PrivateKey") && !all.contains("svg"), "{all}");
        assert!(all.contains("10.77.0.2"));
        // osmosed affiche lui-même `user_only` (signal) : rien sur le terminal.
        assert!(e.tty.shown.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn failed_action_is_an_error_result() {
        let e = engine(
            FakeAssistant::new(
                Ok("jeton"),
                Ok(serde_json::to_string(&ActionResult::err("Paquet introuvable.")).unwrap()),
            ),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("install_packages", args(json!({ "packages": ["nexistepas"] }))).await;
        assert!(out.is_error);
        assert!(out.texts[0].contains("Paquet introuvable."));
    }

    #[tokio::test]
    async fn invalid_calls_are_refused_before_any_backend() {
        let e = engine(
            FakeAssistant::new(Ok("jeton"), Ok(ok_json("x"))),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        for (name, a) in [
            ("format_disk", json!({})),
            ("install_packages", json!({ "packages": ["vim; reboot"] })),
            ("install_packages", json!({ "packages": ["vim"], "extra": 1 })),
            ("remove_packages", json!({ "packages": ["openssh-server"] })),
            ("read_journal", json!({ "unit": null, "priority": null, "lines": 100000 })),
        ] {
            let out = e.call(name, args(a)).await;
            assert!(out.is_error, "{name}");
            assert!(out.texts[0].starts_with("Appel refusé"), "{out:?}");
        }
        assert!(e.assistant.confirms.lock().unwrap().is_empty());
        assert!(e.assistant.execs.lock().unwrap().is_empty());
        assert!(e.broker.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn osmosed_down_tty_yes_goes_to_broker_and_shows_private_data_on_tty() {
        let e = engine(FakeAssistant::down(), FakeBroker::new(Ok(secret_result())), FakeTty::new(TtyAnswer::Yes));
        let out = e.call("remote_add_device", args(json!({ "name": "tel" }))).await;
        assert!(!out.is_error, "{out:?}");
        assert_eq!(out.texts.len(), 1);
        assert!(!out.texts[0].contains("SECRET"));
        assert_eq!(e.tty.prompts.lock().unwrap().len(), 1);
        let calls = e.broker.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let action: BrokerAction = serde_json::from_str(&calls[0]).unwrap();
        assert_eq!(action, BrokerAction::RemoteAddDevice { name: "tel".into() });
        let shown = e.tty.shown.lock().unwrap();
        assert_eq!(shown[0]["filename"], "osmose-tel.conf");
        assert!(e.assistant.execs.lock().unwrap().is_empty(), "pas de jeton : pas d'execute_tool");
    }

    #[tokio::test]
    async fn private_data_not_shown_adds_a_note() {
        let mut tty = FakeTty::new(TtyAnswer::Yes);
        tty.can_show = false;
        let e = engine(FakeAssistant::down(), FakeBroker::new(Ok(secret_result())), tty);
        let out = e.call("remote_add_device", args(json!({ "name": "tel" }))).await;
        assert_eq!(out.texts.len(), 2);
        assert!(out.texts[1].starts_with("Note:"));
        assert!(!out.texts.join("").contains("SECRET"));
    }

    #[tokio::test]
    async fn osmosed_down_tty_no_or_absent_refuses() {
        let e = engine(FakeAssistant::down(), FakeBroker::new(Ok(ok_json("x"))), FakeTty::new(TtyAnswer::No));
        let out = e.call("clean_system", None).await;
        assert!(!out.is_error);
        assert!(out.texts[0].contains("L'utilisateur a refusé"));
        assert!(e.broker.calls.lock().unwrap().is_empty());

        let e = engine(FakeAssistant::down(), FakeBroker::new(Ok(ok_json("x"))), FakeTty::new(TtyAnswer::Unavailable));
        let out = e.call("clean_system", None).await;
        assert!(out.is_error);
        assert!(out.texts[0].starts_with("Confirmation impossible"));
        assert!(e.broker.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn osmosed_down_read_only_goes_straight_to_broker() {
        let e = engine(
            FakeAssistant::down(),
            FakeBroker::new(Ok(ok_json("Journal."))),
            FakeTty::new(TtyAnswer::Unavailable),
        );
        let out = e.call("read_journal", args(json!({ "unit": "ssh.service", "priority": null, "lines": 50 }))).await;
        assert!(!out.is_error, "{out:?}");
        assert!(e.tty.prompts.lock().unwrap().is_empty());
        let action: BrokerAction = serde_json::from_str(&e.broker.calls.lock().unwrap()[0]).unwrap();
        assert_eq!(action, BrokerAction::JournalTail { unit: Some("ssh.service".into()), priority: None, lines: 50 });
    }

    #[tokio::test]
    async fn osmosed_down_local_actions_are_refused() {
        let e = engine(FakeAssistant::down(), FakeBroker::new(Ok(ok_json("x"))), FakeTty::new(TtyAnswer::Yes));
        let out = e.call("system_info", None).await;
        assert!(out.is_error);
        assert!(out.texts[0].contains("osmosed"));
        let out = e.call("run_windows_app", args(json!({ "path": "/home/a/setup.exe" }))).await;
        assert!(out.is_error);
        assert!(out.texts[0].contains("osmosed"));
        assert!(e.tty.prompts.lock().unwrap().is_empty(), "pas de question inutile");
        assert!(e.broker.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn confirmation_failure_is_an_error_without_fallback() {
        let e = engine(
            FakeAssistant::new(Err(BackendError::Failed("refus interne".into())), Ok(ok_json("x"))),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("install_wine", None).await;
        assert!(out.is_error);
        assert!(out.texts[0].contains("refus interne"));
        assert!(e.assistant.execs.lock().unwrap().is_empty());
        assert!(e.tty.prompts.lock().unwrap().is_empty());
        assert!(e.broker.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn execute_failure_does_not_fall_back_to_broker() {
        let e = engine(
            FakeAssistant::new(Ok("jeton"), Err(BackendError::Failed("jeton invalide".into()))),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("install_wine", None).await;
        assert!(out.is_error);
        assert!(out.texts[0].contains("jeton invalide"));
        assert!(e.broker.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unknown_outcome_is_never_replayed() {
        let e = engine(
            FakeAssistant::new(Ok("jeton"), Err(BackendError::Unknown("NoReply".into()))),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("install_packages", args(json!({ "packages": ["gimp"] }))).await;
        assert!(out.is_error);
        assert!(out.texts[0].contains("peut-être été exécutée"), "{out:?}");
        assert!(e.broker.calls.lock().unwrap().is_empty());
        assert!(e.tty.prompts.lock().unwrap().is_empty());

        let e = engine(
            FakeAssistant::new(Err(BackendError::Unknown("délai".into())), Ok(ok_json("x"))),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("install_wine", None).await;
        assert!(out.is_error);
        assert!(e.assistant.execs.lock().unwrap().is_empty());
        assert!(e.tty.prompts.lock().unwrap().is_empty());
        assert!(e.broker.calls.lock().unwrap().is_empty());

        let e = engine(
            FakeAssistant::down(),
            FakeBroker::new(Err(BackendError::Unknown("délai".into()))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("clean_system", None).await;
        assert!(out.is_error);
        assert!(out.texts[0].contains("osmose-broker"), "{out:?}");
        assert_eq!(e.broker.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn osmosed_vanishing_after_confirmation_asks_again_on_tty() {
        let e = engine(
            FakeAssistant::new(Ok("jeton"), Err(BackendError::Unreachable("parti".into()))),
            FakeBroker::new(Ok(ok_json("Fuseau horaire changé."))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("set_timezone", args(json!({ "timezone": "Europe/Paris" }))).await;
        assert!(!out.is_error, "{out:?}");
        assert_eq!(e.tty.prompts.lock().unwrap().len(), 1);
        assert_eq!(e.broker.calls.lock().unwrap().len(), 1);

        let e = engine(
            FakeAssistant::new(Ok("jeton"), Err(BackendError::Unreachable("parti".into()))),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Unavailable),
        );
        let out = e.call("set_timezone", args(json!({ "timezone": "Europe/Paris" }))).await;
        assert!(out.is_error);
        assert!(e.broker.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unreadable_or_unreachable_backends() {
        let e = engine(
            FakeAssistant::new(Ok("jeton"), Ok("pas du json".into())),
            FakeBroker::new(Ok(ok_json("x"))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("failed_units", None).await;
        assert!(out.is_error);
        assert!(out.texts[0].contains("illisible"));
        assert!(!out.texts[0].contains("pas du json"));

        let e = engine(
            FakeAssistant::down(),
            FakeBroker::new(Err(BackendError::Unreachable("x".into()))),
            FakeTty::new(TtyAnswer::Yes),
        );
        let out = e.call("failed_units", None).await;
        assert!(out.is_error);
        assert_eq!(out.texts[0], BROKER_DOWN);
    }
}
