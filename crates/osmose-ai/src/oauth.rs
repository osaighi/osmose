//! Briques OAuth 2.0 / OpenID Connect pour un client public natif :
//! PKCE S256 (RFC 7636), valeurs aléatoires (`state`, `nonce`), écoute loopback `127.0.0.1`,
//! analyse d'une URL de retour collée, découverte OIDC et vérification d'un ID token (JWKS).

use std::collections::VecDeque;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::jwk::{AlgorithmParameters, JwkSet, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{AbortHandle, JoinSet};

use crate::AiError;

/// Chemin de retour (doit rester identique : seul le port peut varier).
pub const CALLBACK_PATH: &str = "/auth/callback";
/// Port loopback préféré.
pub const PREFERRED_PORT: u16 = 1455;

// ---------------------------------------------------------------- aléa et PKCE

/// `n` octets aléatoires (générateur cryptographique), encodés en base64url sans remplissage.
pub fn random_urlsafe(n: usize) -> String {
    let mut buf = vec![0u8; n];
    rand::fill(&mut buf[..]);
    URL_SAFE_NO_PAD.encode(&buf)
}

/// `code_challenge` S256 : base64url(SHA-256(verifier)) sans remplissage.
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[derive(Debug, Clone)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    /// Vérificateur de 43 caractères (32 octets aléatoires), conforme à RFC 7636 §4.1.
    pub fn generate() -> Self {
        let verifier = random_urlsafe(32);
        let challenge = pkce_challenge(&verifier);
        Self { verifier, challenge }
    }
}

// ---------------------------------------------------------------- retour d'autorisation

/// Paramètres reçus sur `/auth/callback`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallbackParams {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
    pub client_id: Option<String>,
    pub scope: Option<String>,
}

impl CallbackParams {
    pub fn from_query(query: &str) -> Self {
        let mut p = CallbackParams::default();
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            let slot = match k.as_ref() {
                "code" => &mut p.code,
                "state" => &mut p.state,
                "error" => &mut p.error,
                "error_description" => &mut p.error_description,
                "client_id" => &mut p.client_id,
                "scope" => &mut p.scope,
                _ => continue,
            };
            // Paramètre répété : on garde le premier (une valeur dupliquée est suspecte).
            if slot.is_none() {
                *slot = Some(v.into_owned());
            }
        }
        p
    }
}

/// Analyse une URL de retour collée par l'utilisateur
/// (`http://127.0.0.1:<port>/auth/callback?code=…&state=…`, ou seulement sa partie `?…`).
pub fn parse_pasted_callback(input: &str) -> Result<CallbackParams, AiError> {
    let input = input.trim();
    if input.is_empty() || input.len() > 16 * 1024 {
        return Err(AiError::LoginFailed("adresse de retour vide ou trop longue".into()));
    }
    let query = if input.starts_with("http://") || input.starts_with("https://") {
        let url = url::Url::parse(input).map_err(|_| AiError::LoginFailed("adresse de retour illisible".into()))?;
        let host_ok = matches!(url.host_str(), Some("127.0.0.1") | Some("localhost") | Some("[::1]"));
        if !host_ok || url.path() != CALLBACK_PATH {
            return Err(AiError::LoginFailed(format!(
                "ce n'est pas l'adresse de retour attendue (http://127.0.0.1:<port>{CALLBACK_PATH}?…)"
            )));
        }
        url.query().unwrap_or("").to_string()
    } else {
        let q = input.strip_prefix(CALLBACK_PATH).unwrap_or(input);
        q.strip_prefix('?').unwrap_or(q).to_string()
    };
    let params = CallbackParams::from_query(&query);
    if params.code.is_none() && params.error.is_none() {
        return Err(AiError::LoginFailed("l'adresse collée ne contient ni code ni erreur".into()));
    }
    Ok(params)
}

/// Délai maximal de lecture de l'en-tête d'une requête (le navigateur l'envoie aussitôt connecté).
const HEAD_TIMEOUT: Duration = Duration::from_secs(3);
/// Délai maximal d'écriture d'une réponse.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Connexions lues en parallèle au plus ; au-delà, la plus ancienne est abandonnée.
const MAX_PENDING_CONNECTIONS: usize = 64;

/// Écoute loopback sur `127.0.0.1` (jamais `localhost`).
///
/// Chaque connexion est lue dans sa propre tâche, avec un délai court : une connexion muette
/// (autre utilisateur local, préconnexion du navigateur) ne retarde jamais le retour du navigateur.
/// Le nombre de lectures simultanées est borné ; au-delà, la plus ancienne est abandonnée.
pub struct CallbackListener {
    listener: TcpListener,
    port: u16,
    /// Lectures d'en-tête en cours ; `Some` seulement pour une requête `GET /auth/callback`.
    reading: JoinSet<Option<(TcpStream, CallbackParams)>>,
    /// Ordre d'arrivée des lectures en cours (éviction de la plus ancienne).
    order: VecDeque<AbortHandle>,
}

/// Connexion du navigateur en attente de la page de réponse.
pub struct PendingReply {
    stream: TcpStream,
}

impl CallbackListener {
    /// Essaie `preferred` puis un port libre attribué par le système.
    pub async fn bind(preferred: u16) -> std::io::Result<Self> {
        let listener = match TcpListener::bind(("127.0.0.1", preferred)).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind(("127.0.0.1", 0)).await?,
        };
        let port = listener.local_addr()?.port();
        Ok(Self { listener, port, reading: JoinSet::new(), order: VecDeque::new() })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}{CALLBACK_PATH}", self.port)
    }

    /// Attend une requête `GET /auth/callback?…`. Les autres requêtes reçoivent une 404.
    ///
    /// Annulable sans perte : les lectures en cours sont conservées pour l'appel suivant.
    pub async fn accept(&mut self) -> std::io::Result<(PendingReply, CallbackParams)> {
        loop {
            tokio::select! {
                r = self.listener.accept() => match r {
                    Ok((stream, _)) => self.track(stream),
                    Err(e) => {
                        // Erreur passagère (trop de descripteurs ouverts…) : libérer la lecture la
                        // plus ancienne et réessayer, sans abandonner l'écoute.
                        tracing::debug!("écoute loopback : {e}");
                        self.evict_oldest();
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                },
                Some(done) = self.reading.join_next(), if !self.reading.is_empty() => {
                    if let Ok(Some((stream, params))) = done {
                        self.order.retain(|h| !h.is_finished());
                        return Ok((PendingReply { stream }, params));
                    }
                }
            }
        }
    }

    fn track(&mut self, stream: TcpStream) {
        self.order.retain(|h| !h.is_finished());
        while self.order.len() >= MAX_PENDING_CONNECTIONS {
            self.evict_oldest();
        }
        let handle = self.reading.spawn(read_request(stream));
        self.order.push_back(handle);
    }

    fn evict_oldest(&mut self) {
        while let Some(h) = self.order.pop_front() {
            if !h.is_finished() {
                h.abort();
                return;
            }
        }
    }
}

/// Lit l'en-tête d'une connexion. Retourne la connexion et ses paramètres pour
/// `GET /auth/callback?…` ; répond 404 à toute autre requête ; abandonne une connexion muette.
async fn read_request(mut stream: TcpStream) -> Option<(TcpStream, CallbackParams)> {
    let head = match tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut stream)).await {
        Ok(Ok(h)) => h,
        _ => return None,
    };
    let first = head.lines().next().unwrap_or("");
    let mut parts = first.split(' ');
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if method == "GET" && path == CALLBACK_PATH {
        return Some((stream, CallbackParams::from_query(query)));
    }
    let _ = tokio::time::timeout(
        WRITE_TIMEOUT,
        write_response(&mut stream, "404 Not Found", &html_page(false, "Page inconnue.")),
    )
    .await;
    None
}

impl PendingReply {
    /// Répond au navigateur avec une courte page en français.
    pub async fn send(mut self, ok: bool, message: &str) {
        let status = if ok { "200 OK" } else { "400 Bad Request" };
        let _ = tokio::time::timeout(WRITE_TIMEOUT, write_response(&mut self.stream, status, &html_page(ok, message)))
            .await;
    }
}

async fn read_head(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && !buf.windows(2).any(|w| w == b"\n\n") {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > 16 * 1024 {
            return Err(std::io::Error::other("en-tête trop long"));
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn write_response(stream: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await?;
    let _ = stream.shutdown().await;
    Ok(())
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// Page HTML minimale affichée dans le navigateur à la fin de la connexion.
pub fn html_page(ok: bool, message: &str) -> String {
    let title = if ok { "Connexion réussie" } else { "Connexion non aboutie" };
    let color = if ok { "#1f7a3a" } else { "#a12a2a" };
    format!(
        "<!doctype html><html lang=\"fr\"><head><meta charset=\"utf-8\"><title>Osmose – {title}</title>\
         <meta name=\"viewport\" content=\"width=device-width\"></head>\
         <body style=\"font-family:sans-serif;max-width:36em;margin:3em auto;padding:0 1em\">\
         <h1 style=\"color:{color}\">{title}</h1><p>{}</p></body></html>",
        html_escape(message)
    )
}

// ---------------------------------------------------------------- OpenID Connect

/// Extrait utile du document de découverte OIDC.
#[derive(Debug, Clone, Deserialize)]
pub struct OidcConfig {
    pub issuer: String,
    #[serde(default)]
    pub jwks_uri: Option<String>,
    #[serde(default)]
    pub revocation_endpoint: Option<String>,
    #[serde(default)]
    pub token_endpoint: Option<String>,
    #[serde(default)]
    pub authorization_endpoint: Option<String>,
}

pub async fn fetch_openid_configuration(http: &reqwest::Client, url: &str) -> Result<OidcConfig, AiError> {
    let resp = http.get(url).send().await?;
    if !resp.status().is_success() {
        return Err(AiError::Unavailable(format!("découverte OpenID ({})", resp.status().as_u16())));
    }
    resp.json().await.map_err(|_| AiError::Protocol("document openid-configuration invalide".into()))
}

pub async fn fetch_jwks(http: &reqwest::Client, url: &str) -> Result<JwkSet, AiError> {
    let resp = http.get(url).send().await?;
    if !resp.status().is_success() {
        return Err(AiError::Unavailable(format!("clés de signature ({})", resp.status().as_u16())));
    }
    resp.json().await.map_err(|_| AiError::Protocol("jeu de clés JWKS invalide".into()))
}

/// Revendications utiles d'un ID token vérifié.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct IdClaims {
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub nonce: Option<String>,
    #[serde(default)]
    pub iat: Option<u64>,
    #[serde(default)]
    pub exp: Option<u64>,
    #[serde(default)]
    pub sid: Option<serde_json::Value>,
}

/// Algorithmes acceptés pour un ID token (jamais `none` ni HMAC).
const ALLOWED_ALGS: &[Algorithm] = &[
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
];

/// Options de vérification d'un ID token.
#[derive(Debug, Clone)]
pub struct IdTokenCheck<'a> {
    pub issuer: &'a str,
    pub client_id: &'a str,
    /// `nonce` attendu (connexion) ; `None` : non vérifié (jeton issu d'un rafraîchissement ou importé).
    pub nonce: Option<&'a str>,
    /// `false` pour accepter un jeton expiré (indice d'identité importé).
    pub check_exp: bool,
}

/// Erreur de vérification : `UnknownKey` invite à recharger le JWKS (rotation de clés).
#[derive(Debug)]
pub enum IdTokenError {
    UnknownKey,
    Invalid(String),
}

impl From<IdTokenError> for AiError {
    fn from(e: IdTokenError) -> Self {
        match e {
            IdTokenError::UnknownKey => AiError::LoginFailed("ID token signé par une clé inconnue".into()),
            IdTokenError::Invalid(m) => AiError::LoginFailed(format!("ID token invalide ({m})")),
        }
    }
}

/// Vérifie signature (clé du JWKS désignée par `kid`), `iss`, `aud`, `exp`, `iat`, `sub`, `nonce`.
pub fn verify_id_token(token: &str, jwks: &JwkSet, check: &IdTokenCheck<'_>) -> Result<IdClaims, IdTokenError> {
    let bad = |m: &str| IdTokenError::Invalid(m.to_string());
    let header = jsonwebtoken::decode_header(token).map_err(|_| bad("en-tête illisible"))?;
    if !ALLOWED_ALGS.contains(&header.alg) {
        return Err(bad("algorithme refusé"));
    }
    let kid = header.kid.as_deref().filter(|k| !k.trim().is_empty()).ok_or_else(|| bad("kid absent"))?;
    let mut candidates = jwks.keys.iter().filter(|k| k.common.key_id.as_deref() == Some(kid));
    let jwk = candidates.next().ok_or(IdTokenError::UnknownKey)?;
    if candidates.next().is_some() {
        return Err(bad("kid ambigu"));
    }
    if let Some(u) = &jwk.common.public_key_use
        && *u != PublicKeyUse::Signature
    {
        return Err(bad("clé non destinée à la signature"));
    }
    if let Some(ka) = jwk.common.key_algorithm {
        let alg: Algorithm = ka.to_string().parse().map_err(|_| bad("algorithme de clé inconnu"))?;
        if alg != header.alg {
            return Err(bad("algorithme incohérent avec la clé"));
        }
    }
    match &jwk.algorithm {
        AlgorithmParameters::RSA(rsa) => {
            let n = URL_SAFE_NO_PAD.decode(rsa.n.trim_end_matches('=')).map_err(|_| bad("module RSA illisible"))?;
            let bits = (n.len() * 8).saturating_sub(n.first().map(|b| b.leading_zeros() as usize).unwrap_or(8));
            if bits < 2048
                || !matches!(
                    header.alg,
                    Algorithm::RS256
                        | Algorithm::RS384
                        | Algorithm::RS512
                        | Algorithm::PS256
                        | Algorithm::PS384
                        | Algorithm::PS512
                )
            {
                return Err(bad("clé RSA trop faible ou inadaptée"));
            }
        }
        AlgorithmParameters::EllipticCurve(_) => {
            if !matches!(header.alg, Algorithm::ES256 | Algorithm::ES384) {
                return Err(bad("clé EC inadaptée"));
            }
        }
        _ => return Err(bad("type de clé refusé")),
    }
    let key = DecodingKey::from_jwk(jwk).map_err(|_| bad("clé illisible"))?;
    let mut v = Validation::new(header.alg);
    v.leeway = 5;
    v.set_issuer(&[check.issuer]);
    v.set_audience(&[check.client_id]);
    v.validate_exp = check.check_exp;
    v.set_required_spec_claims(if check.check_exp {
        &["exp", "iss", "aud", "sub"][..]
    } else {
        &["iss", "aud", "sub"][..]
    });
    let data = jsonwebtoken::decode::<IdClaims>(token, &key, &v).map_err(|e| {
        use jsonwebtoken::errors::ErrorKind as K;
        match e.kind() {
            K::ExpiredSignature => bad("expiré"),
            K::InvalidIssuer => bad("émetteur inattendu"),
            K::InvalidAudience => bad("audience inattendue"),
            K::InvalidSignature => bad("signature invalide"),
            K::MissingRequiredClaim(c) => IdTokenError::Invalid(format!("revendication {c} absente")),
            _ => bad("jeton rejeté"),
        }
    })?;
    let claims = data.claims;
    if claims.sub.trim().is_empty() {
        return Err(bad("sujet vide"));
    }
    if claims.iat.is_none() {
        return Err(bad("iat absent"));
    }
    if let Some(sid) = &claims.sid
        && !sid.as_str().is_some_and(|s| !s.trim().is_empty())
    {
        return Err(bad("sid invalide"));
    }
    if let Some(expected) = check.nonce {
        match &claims.nonce {
            Some(n) if crate::util::ct_eq(n, expected) => {}
            _ => return Err(bad("nonce différent")),
        }
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_rfc7636_appendix_b() {
        // RFC 7636, annexe B.
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let p = Pkce::generate();
        assert_eq!(p.verifier.len(), 43);
        assert!(p.verifier.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
        assert_eq!(p.challenge, pkce_challenge(&p.verifier));
        assert_ne!(Pkce::generate().verifier, p.verifier);
    }

    #[test]
    fn random_values_are_distinct_and_urlsafe() {
        let a = random_urlsafe(32);
        let b = random_urlsafe(32);
        assert_ne!(a, b);
        assert_eq!(a.len(), 43);
        assert!(!a.contains('=') && !a.contains('+') && !a.contains('/'));
    }

    #[test]
    fn pasted_callback_parsing() {
        let p = parse_pasted_callback(
            " http://127.0.0.1:1455/auth/callback?code=abc&scope=openid+email&state=xyz&client_id=oaiapp_1 \n",
        )
        .unwrap();
        assert_eq!(p.code.as_deref(), Some("abc"));
        assert_eq!(p.state.as_deref(), Some("xyz"));
        assert_eq!(p.client_id.as_deref(), Some("oaiapp_1"));
        assert_eq!(p.scope.as_deref(), Some("openid email"));
        let e = parse_pasted_callback("http://127.0.0.1:5000/auth/callback?error=access_denied&state=s").unwrap();
        assert_eq!(e.error.as_deref(), Some("access_denied"));
        // Partie requête seule.
        assert_eq!(parse_pasted_callback("?code=c&state=s").unwrap().code.as_deref(), Some("c"));
        // Mauvais chemin, mauvais hôte, rien d'utile.
        assert!(parse_pasted_callback("http://127.0.0.1:1455/callback?code=a&state=b").is_err());
        assert!(parse_pasted_callback("https://evil.example/auth/callback?code=a&state=b").is_err());
        assert!(parse_pasted_callback("http://127.0.0.1:1455/auth/callback?foo=bar").is_err());
        assert!(parse_pasted_callback("").is_err());
        // Paramètre dupliqué : le premier l'emporte.
        assert_eq!(CallbackParams::from_query("state=a&state=b").state.as_deref(), Some("a"));
    }

    #[test]
    fn html_page_escapes() {
        let page = html_page(false, "<script>alert(1)</script>");
        assert!(!page.contains("<script>"));
        assert!(page.contains("&lt;script&gt;"));
        assert!(page.contains("lang=\"fr\""));
    }

    #[tokio::test]
    async fn loopback_listener_serves_callback() {
        let mut l = CallbackListener::bind(0).await.unwrap();
        let port = l.port();
        assert_eq!(l.redirect_uri(), format!("http://127.0.0.1:{port}/auth/callback"));
        let client = tokio::spawn(async move {
            let http = reqwest::Client::new();
            let nf = http.get(format!("http://127.0.0.1:{port}/favicon.ico")).send().await.unwrap();
            assert_eq!(nf.status().as_u16(), 404);
            let r = http.get(format!("http://127.0.0.1:{port}/auth/callback?code=c1&state=s1")).send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        });
        let (reply, params) = l.accept().await.unwrap();
        assert_eq!(params.code.as_deref(), Some("c1"));
        assert_eq!(params.state.as_deref(), Some("s1"));
        reply.send(true, "Vous pouvez fermer cet onglet.").await;
        let (status, body) = client.await.unwrap();
        assert_eq!(status, 200);
        assert!(body.contains("Connexion réussie"));
        assert!(body.contains("Vous pouvez fermer cet onglet."));
    }

    /// Des connexions muettes (autre utilisateur local) ne retardent pas le retour du navigateur,
    /// même au-delà de la limite de lectures simultanées.
    #[tokio::test]
    async fn idle_connections_do_not_delay_the_callback() {
        let mut l = CallbackListener::bind(0).await.unwrap();
        let port = l.port();
        let server = tokio::spawn(async move {
            let mut answered = 0;
            loop {
                let (reply, params) = l.accept().await.unwrap();
                answered += 1;
                let ok = params.state.as_deref() == Some("bon");
                reply.send(ok, "fin").await;
                if ok {
                    return answered;
                }
            }
        });
        let mut idle = Vec::new();
        for _ in 0..(MAX_PENDING_CONNECTIONS + 10) {
            idle.push(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
        }
        // Requête incomplète (en-tête jamais terminé) : également ignorée.
        let mut partial = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        partial.write_all(b"GET /auth/callback?state=x HTTP/1.1\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;

        let start = std::time::Instant::now();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let nf = http.get(format!("http://127.0.0.1:{port}/favicon.ico")).send().await.unwrap();
        assert_eq!(nf.status().as_u16(), 404);
        let r = http.get(format!("http://127.0.0.1:{port}/auth/callback?code=c&state=mauvais")).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 400);
        let r = http.get(format!("http://127.0.0.1:{port}/auth/callback?code=c&state=bon")).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        assert!(start.elapsed() < Duration::from_secs(2), "retour servi en {:?}", start.elapsed());
        assert_eq!(server.await.unwrap(), 2);
        drop((idle, partial));
    }

    #[tokio::test]
    async fn bind_falls_back_to_ephemeral_port() {
        let first = CallbackListener::bind(0).await.unwrap();
        let second = CallbackListener::bind(first.port()).await.unwrap();
        assert_ne!(first.port(), second.port());
    }
}
