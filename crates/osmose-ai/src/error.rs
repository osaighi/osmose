//! Erreurs des fournisseurs (messages en français, affichables tels quels).

#[derive(Debug, thiserror::Error)]
pub enum AiError {
    #[error("Aucun compte IA n'est lié. Connectez-vous d'abord.")]
    NotLinked,
    #[error("Session expirée : reconnectez-vous ({0}).")]
    ReauthRequired(String),
    #[error("{}{}", osmose_proto::assistant::USAGE_LIMIT_PREFIX, .0)]
    UsageLimit(String),
    #[error("Service momentanément indisponible : {0}")]
    Unavailable(String),
    #[error("Requête refusée par le fournisseur : {0}")]
    Rejected(String),
    #[error("Connexion refusée : {0}")]
    LoginFailed(String),
    #[error("Réseau : {0}")]
    Network(String),
    #[error("Réponse invalide du fournisseur : {0}")]
    Protocol(String),
    #[error("Non pris en charge : {0}")]
    Unsupported(String),
    #[error("Annulé.")]
    Cancelled,
    #[error("Erreur interne : {0}")]
    Internal(String),
}

impl From<reqwest::Error> for AiError {
    fn from(e: reqwest::Error) -> Self {
        AiError::Network(e.without_url().to_string())
    }
}

impl From<std::io::Error> for AiError {
    fn from(e: std::io::Error) -> Self {
        AiError::Internal(e.to_string())
    }
}
