use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use jsonwebtoken::jwk::{Jwk, PublicKeyUse};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::json;
use wiremock::matchers::{bearer_token, body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::types::{Effort, Message};

const KEY: &str = include_str!("../../tests/fixtures/test_rsa_key.pem");
const OTHER_KEY: &str = include_str!("../../tests/fixtures/other_rsa_key.pem");
const CLIENT: &str = "oaiapp_test123";
const TOKEN_PATH: &str = "/api/accounts/oauth/token";

fn jwk(pem: &str, kid: &str) -> Jwk {
    let k = EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap();
    let mut j = Jwk::from_encoding_key(&k, Algorithm::RS256).unwrap();
    j.common.key_id = Some(kid.into());
    j.common.public_key_use = Some(PublicKeyUse::Signature);
    j
}

fn sign(pem: &str, kid: Option<&str>, claims: &Value) -> String {
    let mut h = Header::new(Algorithm::RS256);
    h.kid = kid.map(str::to_string);
    jsonwebtoken::encode(&h, claims, &EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap()).unwrap()
}

fn query(url: &str) -> Vec<(String, String)> {
    url::Url::parse(url).unwrap().query_pairs().into_owned().collect()
}

fn param(q: &[(String, String)], k: &str) -> Option<String> {
    q.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
}

fn form(body: &[u8]) -> Vec<(String, String)> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

fn callback(port: u16, q: &str) -> String {
    format!("http://127.0.0.1:{port}/auth/callback?{q}")
}

async fn browser(url: &str) -> (u16, String) {
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let r = http.get(url).send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

struct Env {
    server: MockServer,
    dir: tempfile::TempDir,
    cg: ChatGpt,
}

impl Env {
    /// Serveur de test sans JWKS.
    async fn bare(settings: AiSettings) -> Self {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let cfg = Self::config(&server, &dir);
        Self { cg: ChatGpt::with_config(settings, cfg), server, dir }
    }

    async fn new() -> Self {
        Self::with_settings(AiSettings::default()).await
    }

    async fn with_settings(settings: AiSettings) -> Self {
        let env = Self::bare(settings).await;
        Mock::given(method("GET"))
            .and(path("/.well-known/jwks.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "keys": [jwk(KEY, "k1")] })))
            .mount(&env.server)
            .await;
        env
    }

    fn config(server: &MockServer, dir: &tempfile::TempDir) -> ChatGptConfig {
        ChatGptConfig {
            endpoints: Endpoints::under(&server.uri()),
            store: CredentialStore::at(dir.path().join("creds")),
            host_id_file: dir.path().join("system-agent-host-id"),
            host_id_fallback: dir.path().join("config/agent-host-id"),
            loopback_port: 0,
        }
    }

    fn cfg(&self) -> ChatGptConfig {
        Self::config(&self.server, &self.dir)
    }

    fn claims(&self, nonce: Option<&str>) -> Value {
        let now = now_unix();
        let mut c = json!({
            "iss": self.server.uri(), "aud": CLIENT, "sub": "user-1", "email": "camille@example.com",
            "iat": now, "exp": now + 3600, "sid": "sess-1",
        });
        if let Some(n) = nonce {
            c["nonce"] = json!(n);
        }
        c
    }

    fn id_token(&self, nonce: Option<&str>) -> String {
        sign(KEY, Some("k1"), &self.claims(nonce))
    }

    fn record(&self, access_expired: bool) -> CredentialRecord {
        CredentialRecord {
            email: Some("camille@example.com".into()),
            issuer: self.server.uri(),
            subject: "user-1".into(),
            client_id: CLIENT.into(),
            ext_agent_host_id: "urn:uuid:3f2504e0-4f89-41d3-9a0c-0305e82c3301".into(),
            id_token: Some(self.id_token(None)),
            access_token: Some("at-1".into()),
            refresh_token: Some("rt-1".into()),
            token_type: Some("Bearer".into()),
            expires_in: Some(3600),
            scopes: split_scopes(SCOPES),
            saved_at: rfc3339_utc(now_unix() - if access_expired { 4000 } else { 0 }),
        }
    }

    fn seed(&self, rec: &CredentialRecord) {
        self.cfg().store.save_json(CREDENTIAL_NAME, &serde_json::to_value(rec).unwrap()).unwrap();
    }

    fn stored(&self) -> Option<CredentialRecord> {
        self.cfg().store.load_json(CREDENTIAL_NAME).map(|v| serde_json::from_value(v).unwrap())
    }

    async fn token_requests(&self) -> Vec<Vec<(String, String)>> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() == "POST" && r.url.path() == TOKEN_PATH)
            .map(|r| form(&r.body))
            .collect()
    }

    async fn requests_to(&self, p: &str) -> usize {
        self.server.received_requests().await.unwrap().iter().filter(|r| r.url.path() == p).count()
    }

    /// Réponse du point de jeton à l'échange de code (une seule fois).
    async fn mount_exchange(&self, id_token: String, scope: &str) {
        Mock::given(method("POST"))
            .and(path(TOKEN_PATH))
            .and(body_string_contains("grant_type=authorization_code"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-1", "refresh_token": "rt-1", "id_token": id_token,
                "token_type": "Bearer", "expires_in": 3600, "scope": scope,
            })))
            .up_to_n_times(1)
            .mount(&self.server)
            .await;
    }
}

fn attempt(ch: &LoginChallenge) -> (Vec<(String, String)>, u16, String, String) {
    let q = query(ch.authorize_url.as_deref().unwrap());
    let state = param(&q, "state").unwrap();
    let nonce = param(&q, "nonce").unwrap();
    (q, ch.callback_port.unwrap(), state, nonce)
}

// ------------------------------------------------------------------ URL d'autorisation

#[test]
fn authorize_url_new_registration() {
    let r = AuthorizeRequest {
        client_id: None,
        ext_agent_host_id: "urn:uuid:3f2504e0-4f89-41d3-9a0c-0305e82c3301",
        redirect_uri: "http://127.0.0.1:1455/auth/callback",
        state: "st",
        nonce: "no",
        code_challenge: "ch",
        id_token_hint: Some("idt"),
        login_hint: Some("a@example.com"),
        prompt_consent: false,
    };
    let url = authorize_url(&Endpoints::default(), &r).unwrap();
    assert!(url.starts_with(
        "https://auth.openai.com/api/accounts/authorize?client_id=dynamic_agent_client&agent_name_hint=Osmose&"
    ));
    assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback"));
    let q = query(&url);
    let keys: Vec<&str> = q.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "client_id",
            "agent_name_hint",
            "ext_agent_host_id",
            "response_type",
            "redirect_uri",
            "scope",
            "resource",
            "state",
            "nonce",
            "code_challenge_method",
            "code_challenge"
        ]
    );
    assert_eq!(param(&q, "response_type").unwrap(), "code");
    assert_eq!(
        param(&q, "scope").unwrap(),
        "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"
    );
    assert_eq!(param(&q, "resource").unwrap(), "https://api.openai.com/v1");
    assert_eq!(param(&q, "code_challenge_method").unwrap(), "S256");
    assert_eq!(param(&q, "ext_agent_host_id").unwrap(), "urn:uuid:3f2504e0-4f89-41d3-9a0c-0305e82c3301");
}

#[test]
fn authorize_url_reauthorization() {
    let r = AuthorizeRequest {
        client_id: Some(CLIENT),
        ext_agent_host_id: "urn:uuid:3f2504e0-4f89-41d3-9a0c-0305e82c3301",
        redirect_uri: "http://127.0.0.1:40000/auth/callback",
        state: "st",
        nonce: "no",
        code_challenge: "ch",
        id_token_hint: Some("idt"),
        login_hint: Some("a@example.com"),
        prompt_consent: true,
    };
    let q = query(&authorize_url(&Endpoints::default(), &r).unwrap());
    let keys: Vec<&str> = q.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "client_id",
            "ext_agent_host_id",
            "id_token_hint",
            "login_hint",
            "response_type",
            "redirect_uri",
            "scope",
            "resource",
            "state",
            "nonce",
            "code_challenge_method",
            "code_challenge",
            "prompt"
        ]
    );
    assert_eq!(param(&q, "client_id").unwrap(), CLIENT);
    assert_eq!(param(&q, "id_token_hint").unwrap(), "idt");
    assert_eq!(param(&q, "login_hint").unwrap(), "a@example.com");
    assert_eq!(param(&q, "prompt").unwrap(), "consent");
}

// ------------------------------------------------------------------ connexion

#[tokio::test]
async fn loopback_flow_new_registration() {
    let env = Env::new().await;
    let mut rx = env.cg.status_watch();
    assert!(!rx.borrow().linked);
    let ch = env.cg.start_login().await.unwrap();
    assert_eq!(ch.provider, Some(ProviderKind::Chatgpt));
    assert!(ch.accepts_callback_paste);
    assert!(ch.terminal_command.is_none());
    assert!(ch.instructions_fr.contains("ssh -L"));
    let (q, port, state, nonce) = attempt(&ch);
    assert_eq!(param(&q, "client_id").unwrap(), DYNAMIC_CLIENT_ID);
    assert_eq!(param(&q, "agent_name_hint").unwrap(), "Osmose");
    assert!(param(&q, "id_token_hint").is_none());
    assert_eq!(param(&q, "redirect_uri").unwrap(), format!("http://127.0.0.1:{port}/auth/callback"));
    // Identifiant d'hôte créé dans le repli utilisateur (0600), stable.
    let host = param(&q, "ext_agent_host_id").unwrap();
    assert!(valid_host_id(&host) && host.starts_with("urn:uuid:"));
    let fallback = env.dir.path().join("config/agent-host-id");
    assert_eq!(fs::read_to_string(&fallback).unwrap(), host);
    assert_eq!(fs::metadata(&fallback).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(env.cg.host_id().unwrap(), host);

    env.mount_exchange(env.id_token(Some(&nonce)), SCOPES).await;

    // Une réponse étrangère (state différent) n'interrompt pas l'attente.
    let (status, body) = browser(&callback(port, &format!("code=zzz&state=autre&client_id={CLIENT}"))).await;
    assert_eq!(status, 400);
    assert!(body.contains("state"));
    let (status, body) = browser(&callback(
        port,
        &format!("code=c1&state={state}&client_id={CLIENT}&scope=openid+chatgpt.tokens.use.direct"),
    ))
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Connexion réussie"));

    tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|s| s.linked)).await.unwrap().unwrap();
    assert_eq!(rx.borrow().account_label.as_deref(), Some("c***@example.com"));

    let rec = env.stored().unwrap();
    assert_eq!(rec.client_id, CLIENT);
    assert_eq!(rec.ext_agent_host_id, host);
    assert_eq!(rec.subject, "user-1");
    assert_eq!(rec.issuer, env.server.uri());
    assert_eq!(rec.refresh_token.as_deref(), Some("rt-1"));
    assert!(rec.has_plan_scope());
    let file = env.dir.path().join("creds/chatgpt.json");
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

    // Échange : client public, PKCE cohérent avec le défi envoyé.
    let reqs = env.token_requests().await;
    assert_eq!(reqs.len(), 1);
    let f = &reqs[0];
    assert_eq!(param(f, "grant_type").unwrap(), "authorization_code");
    assert_eq!(param(f, "client_id").unwrap(), CLIENT);
    assert_eq!(param(f, "code").unwrap(), "c1");
    assert_eq!(param(f, "redirect_uri").unwrap(), format!("http://127.0.0.1:{port}/auth/callback"));
    assert_eq!(param(f, "resource").unwrap(), RESOURCE);
    assert!(param(f, "client_secret").is_none());
    assert_eq!(oauth::pkce_challenge(&param(f, "code_verifier").unwrap()), param(&q, "code_challenge").unwrap());
    assert!(env.cg.status().await.linked);
}

#[tokio::test]
async fn paste_flow_errors() {
    let env = Env::new().await;
    // Aucune connexion en cours.
    let e = env.cg.complete_login("http://127.0.0.1:1455/auth/callback?code=c&state=s").await.unwrap_err();
    assert!(matches!(e, AiError::LoginFailed(_)));

    let ch = env.cg.start_login().await.unwrap();
    let (_, port, state, _) = attempt(&ch);
    // state différent : refusé, la tentative reste ouverte.
    let e =
        env.cg.complete_login(&callback(port, &format!("code=c1&state=faux&client_id={CLIENT}"))).await.unwrap_err();
    assert!(e.to_string().contains("state"), "{e}");
    assert!(env.cg.inner.pending.lock().unwrap().is_some());
    // Nouvel enregistrement sans client_id émis : refusé.
    let e = env.cg.complete_login(&callback(port, &format!("code=c1&state={state}"))).await.unwrap_err();
    assert!(e.to_string().contains("client_id"), "{e}");
    assert!(env.cg.inner.pending.lock().unwrap().is_none());
    // Le client_id d'amorçage n'est pas un client_id émis.
    let ch = env.cg.start_login().await.unwrap();
    let (_, port, state, _) = attempt(&ch);
    let e = env
        .cg
        .complete_login(&callback(port, &format!("code=c1&state={state}&client_id={DYNAMIC_CLIENT_ID}")))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("client_id"), "{e}");

    // Refus de l'utilisateur.
    let ch = env.cg.start_login().await.unwrap();
    let (_, port, state, _) = attempt(&ch);
    let e = env.cg.complete_login(&callback(port, &format!("error=access_denied&state={state}"))).await.unwrap_err();
    assert!(e.to_string().contains("refusé"), "{e}");
    // Aucun échange de code n'a eu lieu.
    assert!(env.token_requests().await.is_empty());
    assert!(env.stored().is_none());
    assert!(!env.cg.status().await.linked);
}

#[tokio::test]
async fn paste_flow_completes_and_stops_listener() {
    let env = Env::new().await;
    let ch = env.cg.start_login().await.unwrap();
    let (_, port, state, nonce) = attempt(&ch);
    env.mount_exchange(env.id_token(Some(&nonce)), SCOPES).await;
    let st =
        env.cg.complete_login(&callback(port, &format!("code=c9&state={state}&client_id={CLIENT}"))).await.unwrap();
    assert!(st.linked);
    assert_eq!(st.account_label.as_deref(), Some("c***@example.com"));
    assert!(env.cg.status_watch().borrow().linked);
    // L'écoute loopback est arrêtée : le port n'accepte plus de retour.
    let mut closed = false;
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(closed);
    // Le même retour rejoué n'est plus accepté.
    assert!(
        env.cg.complete_login(&callback(port, &format!("code=c9&state={state}&client_id={CLIENT}"))).await.is_err()
    );
}

#[tokio::test]
async fn nonce_mismatch_rejects_login() {
    let env = Env::new().await;
    let ch = env.cg.start_login().await.unwrap();
    let (_, port, state, _) = attempt(&ch);
    env.mount_exchange(env.id_token(Some("un-autre-nonce")), SCOPES).await;
    let e =
        env.cg.complete_login(&callback(port, &format!("code=c1&state={state}&client_id={CLIENT}"))).await.unwrap_err();
    assert!(e.to_string().contains("nonce"), "{e}");
    // Aucun jeton ni identité enregistrés : seul le client émis est conservé.
    let rec = env.stored().unwrap();
    assert_eq!(rec.client_id, CLIENT);
    assert!(rec.subject.is_empty() && rec.email.is_none() && rec.id_token.is_none() && !rec.has_tokens());
    assert!(!env.cg.status().await.linked);
    let (q, ..) = attempt(&env.cg.start_login().await.unwrap());
    assert_eq!(param(&q, "client_id").unwrap(), CLIENT);
    assert!(param(&q, "agent_name_hint").is_none());
}

/// Doc SIWC (sign-in §3) : « If code exchange returns invalid_grant, discard that code and start a
/// fresh authorization with the issued client ID retained for this attempt. »
#[tokio::test]
async fn failed_exchange_on_first_registration_keeps_issued_client() {
    let env = Env::new().await;
    let ch = env.cg.start_login().await.unwrap();
    let (q, port, state, _) = attempt(&ch);
    assert_eq!(param(&q, "client_id").unwrap(), DYNAMIC_CLIENT_ID);
    let host = param(&q, "ext_agent_host_id").unwrap();
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})))
        .up_to_n_times(1)
        .mount(&env.server)
        .await;
    let e = env
        .cg
        .complete_login(&callback(port, &format!("code=expired&state={state}&client_id={CLIENT}")))
        .await
        .unwrap_err();
    assert!(matches!(&e, AiError::LoginFailed(m) if m.contains("expiré")), "{e:?}");
    let reqs = env.token_requests().await;
    assert_eq!(reqs.len(), 1);
    assert_eq!(param(&reqs[0], "client_id").unwrap(), CLIENT);

    // Le client émis est conservé (fichier 0600), sans jeton ni identité.
    let rec = env.stored().unwrap();
    assert_eq!(rec.client_id, CLIENT);
    assert_eq!(rec.ext_agent_host_id, host);
    assert!(rec.subject.is_empty() && !rec.has_tokens());
    let file = env.dir.path().join("creds/chatgpt.json");
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let st = env.cg.status().await;
    assert!(!st.linked);
    assert!(st.detail.unwrap().contains("inachevée"));

    // Nouvelle autorisation : client émis, sans agent_name_hint (pas de nouvel enregistrement),
    // sans indice d'identité (aucune identité vérifiée).
    let ch = env.cg.start_login().await.unwrap();
    let (q, port, state, nonce) = attempt(&ch);
    assert_eq!(param(&q, "client_id").unwrap(), CLIENT);
    assert!(param(&q, "agent_name_hint").is_none());
    assert!(param(&q, "id_token_hint").is_none());
    assert!(param(&q, "login_hint").is_none());
    assert!(param(&q, "prompt").is_none());
    assert_eq!(param(&q, "ext_agent_host_id").unwrap(), host);
    // Un client_id différent dans le retour est rejeté…
    let e = env
        .cg
        .complete_login(&callback(port, &format!("code=c2&state={state}&client_id=oaiapp_autre")))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("client_id différent"), "{e}");
    assert_eq!(env.stored().unwrap().client_id, CLIENT);

    // … puis la connexion aboutit avec le même client, quel que soit le compte (aucun sujet imposé).
    let ch = env.cg.start_login().await.unwrap();
    let (_, port, state, nonce2) = attempt(&ch);
    assert_ne!(nonce, nonce2);
    env.mount_exchange(env.id_token(Some(&nonce2)), SCOPES).await;
    let st = env.cg.complete_login(&callback(port, &format!("code=c3&state={state}"))).await.unwrap();
    assert!(st.linked);
    let rec = env.stored().unwrap();
    assert_eq!(rec.client_id, CLIENT);
    assert_eq!(rec.subject, "user-1");
    assert_eq!(rec.refresh_token.as_deref(), Some("rt-1"));
    let reqs = env.token_requests().await;
    assert_eq!(param(reqs.last().unwrap(), "client_id").unwrap(), CLIENT);
}

/// `invalid_client` à l'échange : le client émis conservé est oublié (nouvel enregistrement ensuite).
#[tokio::test]
async fn invalid_client_at_exchange_drops_retained_client() {
    let env = Env::new().await;
    let (_, port, state, _) = attempt(&env.cg.start_login().await.unwrap());
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({"error": "invalid_client"})))
        .up_to_n_times(1)
        .mount(&env.server)
        .await;
    assert!(
        env.cg.complete_login(&callback(port, &format!("code=c1&state={state}&client_id={CLIENT}"))).await.is_err()
    );
    assert!(env.stored().is_none_or(|r| r.client_id.is_empty()));
    let (q, ..) = attempt(&env.cg.start_login().await.unwrap());
    assert_eq!(param(&q, "client_id").unwrap(), DYNAMIC_CLIENT_ID);
    assert_eq!(param(&q, "agent_name_hint").unwrap(), "Osmose");
}

#[tokio::test]
async fn reauthorization_uses_issued_client() {
    let env = Env::new().await;
    let mut rec = env.record(true);
    rec.clear_tokens();
    env.seed(&rec);
    let st = env.cg.status().await;
    assert!(!st.linked);
    assert!(st.detail.unwrap().contains("reconnectez-vous"));

    let ch = env.cg.start_login().await.unwrap();
    let (q, port, state, _) = attempt(&ch);
    assert_eq!(param(&q, "client_id").unwrap(), CLIENT);
    assert!(param(&q, "agent_name_hint").is_none());
    assert_eq!(param(&q, "id_token_hint"), rec.id_token);
    assert_eq!(param(&q, "login_hint").unwrap(), "camille@example.com");
    assert!(param(&q, "prompt").is_none());
    // Un client_id différent est rejeté.
    let e = env
        .cg
        .complete_login(&callback(port, &format!("code=c1&state={state}&client_id=oaiapp_autre")))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("client_id différent"), "{e}");
    assert!(env.token_requests().await.is_empty());

    // Un autre compte (sujet différent) est rejeté.
    let ch = env.cg.start_login().await.unwrap();
    let (_, port, state, nonce) = attempt(&ch);
    let mut other = env.claims(Some(&nonce));
    other["sub"] = json!("user-2");
    env.mount_exchange(sign(KEY, Some("k1"), &other), SCOPES).await;
    let e = env.cg.complete_login(&callback(port, &format!("code=c2&state={state}"))).await.unwrap_err();
    assert!(e.to_string().contains("ne correspond pas"), "{e}");

    // Sans client_id dans le retour : le client_id enregistré est utilisé.
    let ch = env.cg.start_login().await.unwrap();
    let (_, port, state, nonce) = attempt(&ch);
    env.mount_exchange(env.id_token(Some(&nonce)), SCOPES).await;
    let st =
        env.cg.complete_login(&callback(port, &format!("code=c3&state={state}&client_id={CLIENT}"))).await.unwrap();
    assert!(st.linked);
    let reqs = env.token_requests().await;
    assert_eq!(param(reqs.last().unwrap(), "client_id").unwrap(), CLIENT);
    assert_eq!(env.stored().unwrap().client_id, CLIENT);
}

#[tokio::test]
async fn declined_plan_scope_keeps_sign_in_but_disables_usage() {
    let env = Env::new().await;
    let ch = env.cg.start_login().await.unwrap();
    let (_, port, state, nonce) = attempt(&ch);
    env.mount_exchange(env.id_token(Some(&nonce)), "openid profile email offline_access resource.invoke").await;
    let st =
        env.cg.complete_login(&callback(port, &format!("code=c1&state={state}&client_id={CLIENT}"))).await.unwrap();
    assert!(!st.linked);
    assert!(st.detail.as_deref().unwrap().contains("forfait"));
    assert_eq!(st.account_label.as_deref(), Some("c***@example.com"));
    assert!(matches!(env.cg.inner.access_token(None).await, Err(AiError::Rejected(_))));
    // La reconnexion redemande le consentement.
    let ch = env.cg.start_login().await.unwrap();
    let (q, ..) = attempt(&ch);
    assert_eq!(param(&q, "prompt").unwrap(), "consent");
    assert_eq!(param(&q, "client_id").unwrap(), CLIENT);
}

// ------------------------------------------------------------------ ID token

#[tokio::test]
async fn id_token_validation() {
    let env = Env::new().await;
    let inner = &env.cg.inner;
    let ok = env.id_token(Some("n1"));
    let c = inner.verify_id(&ok, CLIENT, Some("n1"), true).await.unwrap();
    assert_eq!(c.sub, "user-1");
    assert_eq!(c.email.as_deref(), Some("camille@example.com"));
    // nonce, audience.
    assert!(inner.verify_id(&ok, CLIENT, Some("n2"), true).await.is_err());
    assert!(inner.verify_id(&ok, "oaiapp_autre", Some("n1"), true).await.is_err());
    let with = |patch: Value| {
        let mut c = env.claims(Some("n1"));
        for (k, v) in patch.as_object().unwrap() {
            if v.is_null() {
                c.as_object_mut().unwrap().remove(k);
            } else {
                c[k] = v.clone();
            }
        }
        sign(KEY, Some("k1"), &c)
    };
    let now = now_unix();
    // Émetteur, expiration, revendications obligatoires, sid.
    assert!(inner.verify_id(&with(json!({"iss": "https://evil.example"})), CLIENT, Some("n1"), true).await.is_err());
    let expired = with(json!({"iat": now - 7200, "exp": now - 3600}));
    assert!(inner.verify_id(&expired, CLIENT, Some("n1"), true).await.unwrap_err().to_string().contains("expiré"));
    assert!(inner.verify_id(&expired, CLIENT, Some("n1"), false).await.is_ok());
    assert!(inner.verify_id(&with(json!({"exp": null})), CLIENT, Some("n1"), true).await.is_err());
    assert!(inner.verify_id(&with(json!({"iat": null})), CLIENT, Some("n1"), true).await.is_err());
    assert!(inner.verify_id(&with(json!({"sub": ""})), CLIENT, Some("n1"), true).await.is_err());
    assert!(inner.verify_id(&with(json!({"sid": ""})), CLIENT, Some("n1"), true).await.is_err());
    assert!(inner.verify_id(&with(json!({"nonce": null})), CLIENT, Some("n1"), true).await.is_err());
    // Mauvaise clé sous le même kid, kid absent, HMAC.
    let forged = sign(OTHER_KEY, Some("k1"), &env.claims(Some("n1")));
    assert!(inner.verify_id(&forged, CLIENT, Some("n1"), true).await.unwrap_err().to_string().contains("signature"));
    assert!(inner.verify_id(&sign(KEY, None, &env.claims(Some("n1"))), CLIENT, Some("n1"), true).await.is_err());
    let mut h = Header::new(Algorithm::HS256);
    h.kid = Some("k1".into());
    let hmac = jsonwebtoken::encode(
        &h,
        &env.claims(Some("n1")),
        &EncodingKey::from_secret(b"un-secret-hmac-de-trente-deux-octets-au-moins").unwrap(),
    )
    .unwrap();
    assert!(inner.verify_id(&hmac, CLIENT, Some("n1"), true).await.is_err());
}

#[tokio::test]
async fn jwks_is_refetched_on_unknown_kid() {
    let env = Env::bare(AiSettings::default()).await;
    Mock::given(method("GET"))
        .and(path("/.well-known/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "keys": [jwk(OTHER_KEY, "ancienne")] })))
        .up_to_n_times(1)
        .mount(&env.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "keys": [jwk(KEY, "k1")] })))
        .mount(&env.server)
        .await;
    let tok = env.id_token(None);
    env.cg.inner.verify_id(&tok, CLIENT, None, true).await.unwrap();
    assert_eq!(env.requests_to("/.well-known/jwks.json").await, 2);
    // Ensuite le jeu de clés en cache suffit.
    env.cg.inner.verify_id(&tok, CLIENT, None, true).await.unwrap();
    assert_eq!(env.requests_to("/.well-known/jwks.json").await, 2);
    // Clé toujours inconnue après rechargement : refus.
    let unknown = sign(KEY, Some("inconnue"), &env.claims(None));
    assert!(env.cg.inner.verify_id(&unknown, CLIENT, None, true).await.unwrap_err().to_string().contains("inconnue"));
}

// ------------------------------------------------------------------ jetons

fn refresh_mock(old_rt: &str, body: Value) -> Mock {
    refresh_mock_with(old_rt, ResponseTemplate::new(200).set_body_json(body))
}

fn refresh_mock_with(old_rt: &str, resp: ResponseTemplate) -> Mock {
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains(format!("refresh_token={old_rt}")))
        .respond_with(resp)
}

#[tokio::test]
async fn refresh_is_serialized_and_rotates() {
    let env = Env::new().await;
    env.seed(&env.record(true));
    refresh_mock_with(
        "rt-1",
        ResponseTemplate::new(200)
            .set_body_json(json!({"access_token": "at-2", "refresh_token": "rt-2", "expires_in": 3600, "token_type": "Bearer", "scope": SCOPES}))
            .set_delay(Duration::from_millis(300)),
    )
    .expect(1)
    .mount(&env.server)
    .await;
    // Une seconde instance sur les mêmes fichiers simule un autre processus (verrou de fichier).
    let other = ChatGpt::with_config(AiSettings::default(), env.cfg());
    let mut tasks = Vec::new();
    for i in 0..8 {
        let inner = if i % 2 == 0 { env.cg.inner.clone() } else { other.inner.clone() };
        tasks.push(tokio::spawn(async move { inner.access_token(None).await }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap().unwrap(), "at-2");
    }
    env.server.verify().await;
    let rec = env.stored().unwrap();
    assert_eq!(rec.access_token.as_deref(), Some("at-2"));
    assert_eq!(rec.refresh_token.as_deref(), Some("rt-2"));
    assert!(!rec.needs_refresh(now_unix()));
    let f = env.token_requests().await.remove(0);
    assert_eq!(param(&f, "client_id").unwrap(), CLIENT);
    assert_eq!(param(&f, "resource").unwrap(), RESOURCE);
    // Jeton encore valide : aucun appel.
    assert_eq!(env.cg.inner.access_token(None).await.unwrap(), "at-2");
    assert_eq!(env.token_requests().await.len(), 1);
    // Jeton refusé par l'API (401) : renouvelé même s'il n'a pas expiré ; sans nouveau jeton de
    // rafraîchissement dans la réponse, l'ancien est conservé.
    refresh_mock("rt-2", json!({"access_token": "at-3", "expires_in": 3600})).expect(1).mount(&env.server).await;
    assert_eq!(env.cg.inner.access_token(Some("at-2")).await.unwrap(), "at-3");
    let rec = env.stored().unwrap();
    assert_eq!(rec.refresh_token.as_deref(), Some("rt-2"));
    assert_eq!(rec.scopes, split_scopes(SCOPES));
    env.server.verify().await;
}

#[tokio::test]
async fn terminal_refresh_error_clears_tokens_keeps_client() {
    let env = Env::new().await;
    env.seed(&env.record(true));
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(json!({"error": "refresh_token_reused", "error_description": "x"})),
        )
        .expect(1)
        .mount(&env.server)
        .await;
    let mut rx = env.cg.status_watch();
    assert!(matches!(env.cg.inner.access_token(None).await, Err(AiError::ReauthRequired(_))));
    let rec = env.stored().unwrap();
    assert!(rec.access_token.is_none() && rec.refresh_token.is_none());
    assert_eq!(rec.client_id, CLIENT);
    assert!(rec.id_token.is_some(), "l'ID token reste disponible comme indice");
    assert!(rx.has_changed().unwrap());
    let st = rx.borrow_and_update().clone();
    assert!(!st.linked);
    assert!(st.detail.unwrap().contains("reconnectez-vous"));
    assert!(matches!(env.cg.inner.access_token(None).await, Err(AiError::NotLinked)));
    // La reconnexion réutilise le client émis.
    let ch = env.cg.start_login().await.unwrap();
    assert_eq!(param(&attempt(&ch).0, "client_id").unwrap(), CLIENT);
    env.server.verify().await;
}

#[tokio::test]
async fn invalid_client_forgets_registration() {
    let env = Env::new().await;
    env.seed(&env.record(true));
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({"error": "invalid_client"})))
        .mount(&env.server)
        .await;
    assert!(matches!(env.cg.inner.access_token(None).await, Err(AiError::ReauthRequired(_))));
    let rec = env.stored().unwrap();
    assert!(rec.client_id.is_empty());
    let ch = env.cg.start_login().await.unwrap();
    let (q, ..) = attempt(&ch);
    assert_eq!(param(&q, "client_id").unwrap(), DYNAMIC_CLIENT_ID);
    assert_eq!(param(&q, "agent_name_hint").unwrap(), "Osmose");
}

#[tokio::test]
async fn transient_refresh_error_keeps_tokens() {
    let env = Env::new().await;
    env.seed(&env.record(true));
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "temporarily_unavailable"})))
        .mount(&env.server)
        .await;
    let e = env.cg.inner.access_token(None).await.unwrap_err();
    assert!(!matches!(e, AiError::ReauthRequired(_)), "{e}");
    let rec = env.stored().unwrap();
    assert_eq!(rec.refresh_token.as_deref(), Some("rt-1"));
    // Le statut reste « lié » (le jeton de rafraîchissement est toujours là) avec un détail.
    let st = env.cg.status().await;
    assert!(st.linked);
    assert!(st.detail.unwrap().contains("renouveler"));
}

// ------------------------------------------------------------------ déconnexion

async fn mount_discovery(env: &Env, revocation: &str) {
    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": env.server.uri(),
            "jwks_uri": format!("{}/.well-known/jwks.json", env.server.uri()),
            "revocation_endpoint": revocation,
        })))
        .mount(&env.server)
        .await;
}

#[tokio::test]
async fn logout_revokes_refresh_token() {
    let env = Env::new().await;
    env.seed(&env.record(false));
    mount_discovery(&env, &format!("{}/oauth/revoke", env.server.uri())).await;
    Mock::given(method("POST"))
        .and(path("/oauth/revoke"))
        .and(body_string_contains("token=rt-1"))
        .and(body_string_contains("token_type_hint=refresh_token"))
        .and(body_string_contains(format!("client_id={CLIENT}")))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&env.server)
        .await;
    assert!(env.cg.status().await.linked);
    let st = env.cg.logout().await.unwrap();
    assert!(!st.linked);
    assert_eq!(st.detail.as_deref(), Some("Déconnecté."));
    env.server.verify().await;
    let rec = env.stored().unwrap();
    assert!(!rec.has_tokens() && rec.id_token.is_none());
    assert_eq!(rec.client_id, CLIENT, "l'enregistrement est conservé pour la reconnexion");
    assert!(!env.cg.status_watch().borrow().linked);
    // Oublier l'enregistrement : la prochaine connexion est un nouvel enregistrement.
    env.cg.forget_registration().await.unwrap();
    assert!(env.stored().is_none());
    let ch = env.cg.start_login().await.unwrap();
    assert_eq!(param(&attempt(&ch).0, "client_id").unwrap(), DYNAMIC_CLIENT_ID);
}

#[tokio::test]
async fn logout_retries_revocation_on_server_error() {
    let env = Env::new().await;
    env.seed(&env.record(false));
    mount_discovery(&env, &format!("{}/oauth/revoke", env.server.uri())).await;
    Mock::given(method("POST"))
        .and(path("/oauth/revoke"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&env.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/revoke"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&env.server)
        .await;
    let st = env.cg.logout().await.unwrap();
    assert_eq!(st.detail.as_deref(), Some("Déconnecté."));
    assert_eq!(env.requests_to("/oauth/revoke").await, 2);
}

#[tokio::test]
async fn logout_reports_unconfirmed_revocation() {
    // Point de révocation hors de l'émetteur : le jeton n'y est jamais envoyé.
    let env = Env::new().await;
    env.seed(&env.record(false));
    mount_discovery(&env, "https://evil.example/revoke").await;
    let st = env.cg.logout().await.unwrap();
    assert!(!st.linked);
    assert!(st.detail.unwrap().contains("n'a pas pu être confirmée"));
    assert!(!env.stored().unwrap().has_tokens());

    // Refus explicite du serveur.
    let env = Env::new().await;
    env.seed(&env.record(false));
    mount_discovery(&env, &format!("{}/oauth/revoke", env.server.uri())).await;
    Mock::given(method("POST"))
        .and(path("/oauth/revoke"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&env.server)
        .await;
    let st = env.cg.logout().await.unwrap();
    assert!(st.detail.unwrap().contains("n'a pas pu être confirmée"));
    assert!(!env.stored().unwrap().has_tokens());
}

// ------------------------------------------------------------------ modèles et inférence

#[tokio::test]
async fn models_are_filtered_and_default_is_first() {
    let env = Env::new().await;
    env.seed(&env.record(false));
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(bearer_token("at-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": [
            {"slug": "gpt-a", "display_name": "GPT A", "visibility": "list"},
            {"slug": "cache", "display_name": "Caché", "visibility": "hide"},
            {"slug": "gpt-b", "visibility": "list"},
            {"display_name": "sans slug", "visibility": "list"},
        ]})))
        .expect(1)
        .mount(&env.server)
        .await;
    let models = env.cg.list_models().await.unwrap();
    assert_eq!(
        models,
        vec![
            ModelInfo { slug: "gpt-a".into(), display_name: "GPT A".into() },
            ModelInfo { slug: "gpt-b".into(), display_name: "gpt-b".into() },
        ]
    );
    // Liste en cache.
    assert_eq!(env.cg.default_model().await.unwrap(), "gpt-a");
    env.server.verify().await;

    // Modèle choisi dans les réglages : aucun appel.
    let env = Env::with_settings(AiSettings { chatgpt_model: Some("gpt-b".into()), ..AiSettings::default() }).await;
    assert_eq!(env.cg.default_model().await.unwrap(), "gpt-b");
    assert_eq!(env.requests_to("/v1/models").await, 0);
}

const SSE_OK: &str = "event: response.created\n\
data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\n\
event: response.output_text.delta\n\
data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"Bon\"}\n\n\
event: response.output_text.delta\n\
data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"jour\"}\n\n\
event: response.completed\n\
data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Bonjour\"}]}],\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n";

fn turn_request() -> TurnRequest {
    TurnRequest {
        instructions: "You are Osmose.".into(),
        messages: vec![Message::user_text("Salut")],
        tools: osmose_proto::tools::catalog().into_iter().take(2).collect(),
        effort: Effort::Low,
    }
}

#[tokio::test]
async fn turn_streams_and_renews_token_once_on_401() {
    let env = Env::with_settings(AiSettings { chatgpt_model: Some("gpt-test".into()), ..AiSettings::default() }).await;
    env.seed(&env.record(false));
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(bearer_token("at-1"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({"error": {"code": "token_expired", "message": "expired"}})),
        )
        .expect(1)
        .mount(&env.server)
        .await;
    refresh_mock("rt-1", json!({"access_token": "at-2", "refresh_token": "rt-2", "expires_in": 3600}))
        .expect(1)
        .mount(&env.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(bearer_token("at-2"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(SSE_OK, "text/event-stream"))
        .expect(1)
        .mount(&env.server)
        .await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let out = env.cg.turn(&turn_request(), &tx).await.unwrap();
    assert_eq!(out.message.text(), "Bonjour");
    assert_eq!(out.stop, crate::types::StopKind::EndTurn);
    let mut deltas = Vec::new();
    while let Ok(TurnEvent::TextDelta(d)) = rx.try_recv() {
        deltas.push(d);
    }
    assert_eq!(deltas, ["Bon", "jour"]);
    env.server.verify().await;

    let reqs = env.server.received_requests().await.unwrap();
    let body: Value = reqs.iter().rfind(|r| r.url.path() == "/v1/responses").unwrap().body_json().unwrap();
    assert_eq!(body["model"], "gpt-test");
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
    assert_eq!(body["instructions"], "You are Osmose.");
    assert_eq!(body["tools"][0]["type"], "namespace");
    assert_eq!(body["tools"][0]["name"], "osmose");
    assert_eq!(body["tools"][0]["tools"][0]["strict"], true);
    for forbidden in ["previous_response_id", "max_output_tokens", "temperature", "metadata", "user", "background"] {
        assert!(body.get(forbidden).is_none(), "{forbidden}");
    }
}

#[tokio::test]
async fn turn_maps_plan_errors_to_french() {
    let env = Env::with_settings(AiSettings { chatgpt_model: Some("gpt-test".into()), ..AiSettings::default() }).await;
    env.seed(&env.record(false));
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({"error": {
            "code": "subscription_sharing_usage_limit_exceeded", "message": "limit", "param": null}})))
        .expect(1)
        .mount(&env.server)
        .await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let e = env.cg.turn(&turn_request(), &tx).await.unwrap_err();
    assert!(matches!(e, AiError::UsageLimit(_)));
    assert!(e.to_string().contains("https://chatgpt.com/settings/usage"));

    // Flux sans response.completed : échec.
    let env = Env::with_settings(AiSettings { chatgpt_model: Some("gpt-test".into()), ..AiSettings::default() }).await;
    env.seed(&env.record(false));
    let cut = SSE_OK.split("event: response.completed").next().unwrap().to_string();
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(cut, "text/event-stream"))
        .mount(&env.server)
        .await;
    assert!(env.cg.turn(&turn_request(), &tx).await.is_err());
}

#[tokio::test]
async fn turn_without_link_is_not_linked() {
    let env = Env::with_settings(AiSettings { chatgpt_model: Some("gpt-test".into()), ..AiSettings::default() }).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    assert!(matches!(env.cg.turn(&turn_request(), &tx).await, Err(AiError::NotLinked)));
}

// ------------------------------------------------------------------ import

#[tokio::test]
async fn import_keeps_this_host_id() {
    let env = Env::new().await;
    let mut rec = env.record(false);
    rec.ext_agent_host_id = "urn:uuid:00000000-0000-4000-8000-000000000001".into();
    // ID token expiré : accepté comme indice (signature, émetteur, audience, sujet vérifiés).
    let mut c = env.claims(None);
    c["iat"] = json!(now_unix() - 90_000);
    c["exp"] = json!(now_unix() - 86_400);
    rec.id_token = Some(sign(KEY, Some("k1"), &c));
    rec.email = None;
    let st = env.cg.import_credentials(serde_json::to_value(&rec).unwrap()).await.unwrap();
    assert!(st.linked);
    assert_eq!(st.account_label.as_deref(), Some("c***@example.com"));
    let saved = env.stored().unwrap();
    let here = env.cg.host_id().unwrap();
    assert_eq!(saved.ext_agent_host_id, here);
    assert_ne!(saved.ext_agent_host_id, rec.ext_agent_host_id);
    assert_eq!(saved.refresh_token.as_deref(), Some("rt-1"));
    assert_eq!(saved.email.as_deref(), Some("camille@example.com"));

    let reject = |f: &dyn Fn(&mut Value)| {
        let mut v = serde_json::to_value(env.record(false)).unwrap();
        f(&mut v);
        v
    };
    for (bad, why) in [
        (reject(&|v| v["issuer"] = json!("https://evil.example")), "émetteur"),
        (reject(&|v| v["client_id"] = json!(DYNAMIC_CLIENT_ID)), "client_id"),
        (reject(&|v| v["client_id"] = json!("a b")), "client_id"),
        (reject(&|v| v["subject"] = json!("user-2")), "sujet"),
        (
            reject(&|v| {
                v.as_object_mut().unwrap().remove("access_token");
                v.as_object_mut().unwrap().remove("refresh_token");
            }),
            "jeton",
        ),
        (json!({"pas": "un enregistrement"}), "format"),
    ] {
        let e = env.cg.import_credentials(bad).await.unwrap_err();
        assert!(e.to_string().contains(why), "{why}: {e}");
    }
    // Signature falsifiée.
    let mut forged = env.record(false);
    forged.id_token = Some(sign(OTHER_KEY, Some("k1"), &env.claims(None)));
    assert!(env.cg.import_credentials(serde_json::to_value(&forged).unwrap()).await.is_err());
}

// ------------------------------------------------------------------ divers

#[tokio::test]
async fn host_id_sources() {
    let env = Env::new().await;
    let sys = env.dir.path().join("system-agent-host-id");
    fs::write(&sys, "urn:uuid:3f2504e0-4f89-41d3-9a0c-0305e82c3301\n").unwrap();
    assert_eq!(env.cg.host_id().unwrap(), "urn:uuid:3f2504e0-4f89-41d3-9a0c-0305e82c3301");
    // Fichier système invalide : repli utilisateur créé une fois.
    fs::write(&sys, "n'importe quoi").unwrap();
    let a = env.cg.host_id().unwrap();
    assert!(a.starts_with("urn:uuid:"));
    assert_eq!(env.cg.host_id().unwrap(), a);
    assert!(valid_host_id("urn:ietf:params:oauth:jwk-thumbprint:sha-256:NzbLsXh8uDCcd-6MNwXF4W_7noWXFZAfHkxZsRGC9Xs"));
    assert!(valid_host_id("did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"));
    assert!(!valid_host_id("urn:uuid:pas-un-uuid"));
    assert!(!valid_host_id("machine-de-test"));
}

#[test]
fn record_format_and_expiry() {
    let rec = CredentialRecord {
        email: None,
        issuer: ISSUER.into(),
        subject: "s".into(),
        client_id: CLIENT.into(),
        ext_agent_host_id: "urn:uuid:3f2504e0-4f89-41d3-9a0c-0305e82c3301".into(),
        id_token: None,
        access_token: Some("at".into()),
        refresh_token: None,
        token_type: Some("Bearer".into()),
        expires_in: Some(3600),
        scopes: vec!["openid".into()],
        saved_at: "2026-09-21T23:15:32Z".into(),
    };
    let v = serde_json::to_value(&rec).unwrap();
    let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "access_token",
            "client_id",
            "expires_in",
            "ext_agent_host_id",
            "issuer",
            "saved_at",
            "scopes",
            "subject",
            "token_type"
        ]
    );
    assert_eq!(rec.access_expires_at(), 1_790_032_532 + 3600);
    // Sans saved_at : `exp` du jeton d'accès (JWT), sinon 0.
    let mut r2 = rec.clone();
    r2.saved_at.clear();
    r2.access_token = Some(sign(KEY, Some("k1"), &json!({"exp": 1_800_000_000u64})));
    assert_eq!(r2.access_expires_at(), 1_800_000_000);
    r2.access_token = Some("opaque".into());
    assert_eq!(r2.access_expires_at(), 0);
    assert!(r2.needs_refresh(now_unix()));
}

#[tokio::test]
async fn dropping_the_provider_stops_the_listener() {
    let env = Env::new().await;
    let ch = env.cg.start_login().await.unwrap();
    let port = ch.callback_port.unwrap();
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok());
    let Env { cg, server: _server, dir: _dir } = env;
    drop(cg);
    let mut closed = false;
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(closed);
}
