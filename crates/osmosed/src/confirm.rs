//! Confirmations utilisateur et jetons à usage unique.
//!
//! - Une proposition (`ToolProposal`) est émise par le signal `tool_proposal` puis attendue
//!   (`oneshot`) jusqu'à la réponse `Confirm`, au plus `timeout` : au-delà, c'est un refus.
//!   Si la tâche en attente est annulée, l'entrée est retirée (garde).
//! - Une proposition d'origine `external` (osmose-mcp, osmose-winrun) ne peut pas être
//!   approuvée par la connexion D-Bus qui l'a demandée.
//! - Un jeton (`RequestConfirmation`) est un secret aléatoire de 32 octets (hexadécimal), lié au
//!   SHA-256 de l'invocation canonique, valable `ttl`, consommé au premier usage (même invalide).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use osmose_proto::assistant::{ProposalOrigin, ToolProposal};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::events::{Event, EventTx};

/// Nombre maximal de jetons en attente d'utilisation.
const MAX_TOKENS: usize = 64;
/// Nombre maximal de propositions en attente.
const MAX_PENDING: usize = 32;

struct Pending {
    request_id: String,
    origin: ProposalOrigin,
    /// Nom unique D-Bus du demandeur (propositions externes).
    requester: Option<String>,
    tx: oneshot::Sender<bool>,
}

/// Erreur de réponse à une proposition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerError {
    /// Proposition inconnue, déjà traitée ou expirée.
    Unknown,
    /// Le demandeur tente d'approuver sa propre demande externe.
    SelfApproval,
}

impl AnswerError {
    pub fn message_fr(&self) -> &'static str {
        match self {
            Self::Unknown => "Proposition inconnue, déjà traitée ou expirée.",
            Self::SelfApproval => "Une demande externe ne peut pas être approuvée par le programme qui l'a émise.",
        }
    }
}

pub struct Confirmations {
    pending: Mutex<HashMap<String, Pending>>,
    timeout: Duration,
}

/// Retire la proposition de la table quand l'attente se termine (ou est annulée).
struct PendingGuard<'a> {
    map: &'a Mutex<HashMap<String, Pending>>,
    id: String,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut m) = self.map.lock() {
            m.remove(&self.id);
        }
    }
}

impl Confirmations {
    pub fn new(timeout: Duration) -> Self {
        Self { pending: Mutex::new(HashMap::new()), timeout }
    }

    /// Émet la proposition et attend la réponse. `false` si refusée, expirée ou annulée.
    pub async fn propose(&self, events: &EventTx, proposal: ToolProposal, requester: Option<String>) -> bool {
        let (tx, rx) = oneshot::channel();
        let id = proposal.proposal_id.clone();
        {
            let mut m = self.pending.lock().unwrap();
            if m.len() >= MAX_PENDING {
                tracing::warn!("trop de propositions en attente : refus automatique");
                return false;
            }
            m.insert(
                id.clone(),
                Pending { request_id: proposal.request_id.clone(), origin: proposal.origin, requester, tx },
            );
        }
        let _guard = PendingGuard { map: &self.pending, id };
        let json = match serde_json::to_string(&proposal) {
            Ok(j) => j,
            Err(_) => return false,
        };
        let _ = events.send(Event::ToolProposal { request_id: proposal.request_id.clone(), proposal_json: json });
        matches!(tokio::time::timeout(self.timeout, rx).await, Ok(Ok(true)))
    }

    /// Réponse de l'utilisateur. `sender` : nom unique D-Bus de l'appelant de `Confirm`.
    pub fn answer(
        &self,
        request_id: &str,
        proposal_id: &str,
        approved: bool,
        sender: Option<&str>,
    ) -> Result<(), AnswerError> {
        let mut m = self.pending.lock().unwrap();
        let entry = m.get(proposal_id).ok_or(AnswerError::Unknown)?;
        if entry.request_id != request_id {
            return Err(AnswerError::Unknown);
        }
        if approved
            && entry.origin == ProposalOrigin::External
            && entry.requester.is_some()
            && entry.requester.as_deref() == sender
        {
            return Err(AnswerError::SelfApproval);
        }
        let entry = m.remove(proposal_id).ok_or(AnswerError::Unknown)?;
        // Le récepteur peut avoir disparu (délai dépassé au même instant) : sans importance.
        let _ = entry.tx.send(approved);
        Ok(())
    }

    /// Refuse toutes les propositions d'une requête (annulation).
    pub fn reject_request(&self, request_id: &str) {
        let mut m = self.pending.lock().unwrap();
        let ids: Vec<String> = m.iter().filter(|(_, p)| p.request_id == request_id).map(|(k, _)| k.clone()).collect();
        for id in ids {
            if let Some(p) = m.remove(&id) {
                let _ = p.tx.send(false);
            }
        }
    }

    pub fn pending_count(&self) -> usize {
        self.pending.lock().unwrap().len()
    }
}

// ---------------------------------------------------------------- jetons

struct TokenEntry {
    digest: [u8; 32],
    expires: Instant,
    request_id: String,
}

pub struct Tokens {
    map: Mutex<HashMap<String, TokenEntry>>,
    ttl: Duration,
}

/// Résultat de la consommation d'un jeton.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenCheck {
    /// Jeton valide pour cette invocation ; identifiant de la requête de confirmation.
    Valid(String),
    Unknown,
    Expired,
    /// Jeton émis pour une autre invocation (il est consommé quand même).
    Mismatch,
}

fn hex(bytes: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

impl Tokens {
    pub fn new(ttl: Duration) -> Self {
        Self { map: Mutex::new(HashMap::new()), ttl }
    }

    /// Émet un jeton pour l'invocation dont `digest` est l'empreinte.
    pub fn issue(&self, digest: [u8; 32], request_id: &str) -> String {
        let raw: [u8; 32] = rand::random();
        let token = hex(&raw);
        let now = Instant::now();
        let mut m = self.map.lock().unwrap();
        m.retain(|_, e| e.expires > now);
        while m.len() >= MAX_TOKENS {
            let oldest = m.iter().min_by_key(|(_, e)| e.expires).map(|(k, _)| k.clone());
            match oldest {
                Some(k) => m.remove(&k),
                None => break,
            };
        }
        m.insert(token.clone(), TokenEntry { digest, expires: now + self.ttl, request_id: request_id.to_string() });
        token
    }

    /// Consomme le jeton (une seule tentative) et vérifie qu'il correspond à `digest`.
    pub fn consume(&self, token: &str, digest: &[u8; 32]) -> TokenCheck {
        if token.len() != 64 {
            return TokenCheck::Unknown;
        }
        let entry = self.map.lock().unwrap().remove(token);
        match entry {
            None => TokenCheck::Unknown,
            Some(e) if e.expires <= Instant::now() => TokenCheck::Expired,
            Some(e) if &e.digest != digest => TokenCheck::Mismatch,
            Some(e) => TokenCheck::Valid(e.request_id),
        }
    }

    pub fn len(&self) -> usize {
        self.map.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn proposal(req: &str, id: &str, origin: ProposalOrigin) -> ToolProposal {
        ToolProposal {
            request_id: req.into(),
            proposal_id: id.into(),
            origin,
            tool: "install_packages".into(),
            invocation: serde_json::json!({}),
            summary_fr: "Installer : gimp".into(),
        }
    }

    #[tokio::test]
    async fn approve_and_deny() {
        let c = Arc::new(Confirmations::new(Duration::from_secs(300)));
        let (tx, mut rx) = crate::events::channel();
        for approved in [true, false] {
            let c2 = c.clone();
            let tx2 = tx.clone();
            let h =
                tokio::spawn(async move { c2.propose(&tx2, proposal("r1", "p1", ProposalOrigin::Shell), None).await });
            let ev = rx.recv().await.unwrap();
            let Event::ToolProposal { request_id, proposal_json } = ev else { panic!("{ev:?}") };
            assert_eq!(request_id, "r1");
            let p: ToolProposal = serde_json::from_str(&proposal_json).unwrap();
            assert_eq!(p.proposal_id, "p1");
            // Mauvaise requête : refusé sans effet.
            assert_eq!(c.answer("autre", "p1", true, None), Err(AnswerError::Unknown));
            c.answer("r1", "p1", approved, None).unwrap();
            assert_eq!(h.await.unwrap(), approved);
            assert_eq!(c.pending_count(), 0);
            // Deuxième réponse : inconnue.
            assert_eq!(c.answer("r1", "p1", true, None), Err(AnswerError::Unknown));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_is_a_refusal() {
        let c = Arc::new(Confirmations::new(Duration::from_secs(300)));
        let (tx, mut rx) = crate::events::channel();
        let c2 = c.clone();
        let h = tokio::spawn(async move { c2.propose(&tx, proposal("r", "p", ProposalOrigin::Cli), None).await });
        rx.recv().await.unwrap();
        tokio::time::advance(Duration::from_secs(299)).await;
        assert_eq!(c.pending_count(), 1);
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(!h.await.unwrap());
        assert_eq!(c.pending_count(), 0);
        assert_eq!(c.answer("r", "p", true, None), Err(AnswerError::Unknown));
    }

    #[tokio::test]
    async fn cancelled_wait_removes_entry() {
        let c = Arc::new(Confirmations::new(Duration::from_secs(300)));
        let (tx, mut rx) = crate::events::channel();
        let c2 = c.clone();
        let h = tokio::spawn(async move { c2.propose(&tx, proposal("r", "p", ProposalOrigin::Shell), None).await });
        rx.recv().await.unwrap();
        assert_eq!(c.pending_count(), 1);
        h.abort();
        let _ = h.await;
        assert_eq!(c.pending_count(), 0);
    }

    #[tokio::test]
    async fn external_requester_cannot_self_approve() {
        let c = Arc::new(Confirmations::new(Duration::from_secs(300)));
        let (tx, mut rx) = crate::events::channel();
        let c2 = c.clone();
        let h = tokio::spawn(async move {
            c2.propose(&tx, proposal("x", "p", ProposalOrigin::External), Some(":1.42".into())).await
        });
        rx.recv().await.unwrap();
        assert_eq!(c.answer("x", "p", true, Some(":1.42")), Err(AnswerError::SelfApproval));
        // L'interface graphique (autre connexion) peut approuver.
        c.answer("x", "p", true, Some(":1.7")).unwrap();
        assert!(h.await.unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn tokens_single_use_bound_and_expiring() {
        let t = Tokens::new(Duration::from_secs(600));
        let a = [1u8; 32];
        let b = [2u8; 32];
        let tok = t.issue(a, "req");
        assert_eq!(tok.len(), 64);
        assert!(tok.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(t.consume(&tok, &a), TokenCheck::Valid("req".into()));
        assert_eq!(t.consume(&tok, &a), TokenCheck::Unknown, "usage unique");

        let tok = t.issue(a, "req");
        assert_eq!(t.consume(&tok, &b), TokenCheck::Mismatch);
        assert_eq!(t.consume(&tok, &a), TokenCheck::Unknown, "consommé même en cas d'erreur");

        let tok = t.issue(a, "req");
        tokio::time::advance(Duration::from_secs(601)).await;
        assert_eq!(t.consume(&tok, &a), TokenCheck::Expired);
        assert_ne!(t.issue(a, "r"), t.issue(a, "r"), "jetons aléatoires");
        assert_eq!(t.consume("", &a), TokenCheck::Unknown);
    }

    #[test]
    fn token_table_is_bounded() {
        let t = Tokens::new(Duration::from_secs(600));
        for _ in 0..(MAX_TOKENS + 10) {
            t.issue([0; 32], "r");
        }
        assert!(t.len() <= MAX_TOKENS);
    }
}
