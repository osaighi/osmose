//! Actions système typées exécutées par `osmose-broker` (root).
//!
//! Le broker ne connaît **que** ces actions : pas de shell arbitraire. Chaque action
//! est désérialisée avec `deny_unknown_fields`, puis validée par [`BrokerAction::validate`]
//! **avant** toute vérification polkit ou exécution. Le broker doit refaire cette
//! validation lui-même : un client ne doit jamais être supposé honnête.
//!
//! Transport : JSON sur D-Bus (voir [`crate::dbus::BrokerProxy`]).

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

use crate::wine::WineFix;

/// Nombre maximal de paquets par action.
pub const MAX_PACKAGES: usize = 20;
/// Nombre maximal de lignes de journal renvoyées.
pub const MAX_JOURNAL_LINES: u32 = 500;

/// Services que le broker accepte de redémarrer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AllowedService {
    Xrdp,
    XrdpSesman,
    Wireguard,
    SystemdNetworkd,
    SystemdResolved,
    Ssh,
    Nftables,
}

impl AllowedService {
    /// Nom de l'unité systemd correspondante.
    pub fn unit(self) -> &'static str {
        match self {
            Self::Xrdp => "xrdp.service",
            Self::XrdpSesman => "xrdp-sesman.service",
            Self::Wireguard => "wg-quick@wg0.service",
            Self::SystemdNetworkd => "systemd-networkd.service",
            Self::SystemdResolved => "systemd-resolved.service",
            Self::Ssh => "ssh.service",
            Self::Nftables => "nftables.service",
        }
    }
}

/// Action demandée au broker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrokerAction {
    /// Installer des paquets Debian depuis les dépôts configurés (`apt-get install`).
    PackagesInstall { packages: Vec<String> },
    /// Désinstaller des paquets (`apt-get remove`, jamais `purge` des paquets essentiels).
    PackagesRemove { packages: Vec<String> },
    /// Installer Wine pour l'architecture courante (sources épinglées, voir `paths::WINE_SOURCES`).
    WineInstall {},
    /// Ajouter un appareil WireGuard. La configuration client (avec sa clé privée) est
    /// renvoyée dans [`ActionResult::user_only`] et ne doit **jamais** être transmise au modèle.
    RemoteAddDevice { name: String },
    /// Révoquer un appareil WireGuard.
    RemoteRevokeDevice { name: String },
    /// Lister les appareils WireGuard (lecture seule).
    RemoteListDevices {},
    /// `true` : SSH n'est plus accepté que via WireGuard ; `false` : SSH public (par clés).
    RemoteLockdown { enabled: bool },
    /// Définir le fuseau horaire (doit exister sous /usr/share/zoneinfo).
    SetTimezone { timezone: String },
    /// Définir la langue du système (ex. `fr_FR.UTF-8`).
    SetLocale { locale: String },
    /// Définir la disposition du clavier (ex. `fr`, variante optionnelle `oss`).
    SetKeyboard { layout: String, variant: Option<String> },
    /// Nettoyer caches apt, journaux anciens et fichiers temporaires.
    CleanSystem {},
    /// Redémarrer un service de la liste autorisée.
    RestartService { service: AllowedService },
    /// Lire la fin du journal système (lecture seule, nombre de lignes plafonné).
    JournalTail {
        unit: Option<String>,
        /// Priorité syslog maximale (0 = emerg … 7 = debug).
        priority: Option<u8>,
        lines: u32,
    },
    /// Lister les unités systemd en échec (lecture seule).
    FailedUnits {},
    /// Appliquer un correctif Wine pour une application de l'utilisateur appelant.
    /// (Exécuté par `osmose-winrun` côté utilisateur ; présent ici pour que la
    /// validation et la description soient communes. Le broker le refuse.)
    WineFixApply { app_id: String, fix: WineFix },
}

/// Classe d'autorisation polkit d'une action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolkitClass {
    Read,
    Packages,
    Wine,
    Remote,
    System,
}

impl PolkitClass {
    pub fn action_id(self) -> &'static str {
        match self {
            Self::Read => "org.osmose.broker.read",
            Self::Packages => "org.osmose.broker.packages",
            Self::Wine => "org.osmose.broker.wine",
            Self::Remote => "org.osmose.broker.remote",
            Self::System => "org.osmose.broker.system",
        }
    }
}

/// Erreur de validation d'une action (message en français, affichable).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ValidationError(pub String);

static PACKAGE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9+.\-]{0,99}(:(amd64|arm64|i386|all))?$").unwrap());
static DEVICE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9\-]{0,31}$").unwrap());
static TZ_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_]{1,32}(/[A-Za-z0-9_+\-]{1,32}){0,2}$").unwrap());
static LOCALE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z]{2,3}_[A-Z]{2}\.UTF-8$").unwrap());
static KB_LAYOUT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z]{2,8}$").unwrap());
static KB_VARIANT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9_\-]{0,31}$").unwrap());
static UNIT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9@._\-]{1,128}$").unwrap());
/// Identifiant d'application Windows (nom de préfixe) : minuscules, chiffres, tirets.
pub static APP_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9\-]{0,63}$").unwrap());

/// Paquets que le broker refuse toujours de retirer.
pub const PROTECTED_PACKAGES: &[&str] = &[
    "osmose",
    "osmose-base",
    "systemd-resolved",
    "ca-certificates",
    "systemd",
    "systemd-sysv",
    "libc6",
    "dpkg",
    "apt",
    "base-files",
    "bash",
    "coreutils",
    "openssh-server",
    "xrdp",
    "xorgxrdp",
    "wireguard-tools",
    "nftables",
    "sudo",
    "polkitd",
    "dbus",
    "linux-image-cloud-amd64",
    "linux-image-cloud-arm64",
    "linux-image-amd64",
    "linux-image-arm64",
    "grub-efi-amd64",
    "grub-pc",
    "grub-efi-arm64",
    "login",
    "passwd",
    "util-linux",
    "mount",
];

fn check_packages(packages: &[String]) -> Result<(), ValidationError> {
    if packages.is_empty() {
        return Err(ValidationError("Aucun paquet indiqué.".into()));
    }
    if packages.len() > MAX_PACKAGES {
        return Err(ValidationError(format!("Trop de paquets (maximum {MAX_PACKAGES}).")));
    }
    for p in packages {
        // Un « - » final est le modificateur « retirer » d'apt-get : jamais un vrai nom de paquet.
        if !PACKAGE_RE.is_match(p) || p.split(':').next().is_some_and(|n| n.ends_with('-')) {
            return Err(ValidationError(format!("Nom de paquet invalide : « {p} ».")));
        }
    }
    Ok(())
}

impl BrokerAction {
    /// Validation syntaxique stricte. Doit être appelée par le client **et** par le broker.
    pub fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::PackagesInstall { packages } => check_packages(packages),
            Self::PackagesRemove { packages } => {
                check_packages(packages)?;
                for p in packages {
                    let base = p.split(':').next().unwrap_or(p);
                    if PROTECTED_PACKAGES.contains(&base) {
                        return Err(ValidationError(format!("Le paquet « {base} » est protégé.")));
                    }
                }
                Ok(())
            }
            Self::RemoteAddDevice { name } | Self::RemoteRevokeDevice { name } => {
                if DEVICE_RE.is_match(name) {
                    Ok(())
                } else {
                    Err(ValidationError(
                        "Nom d'appareil invalide (minuscules, chiffres et tirets, 32 caractères max).".into(),
                    ))
                }
            }
            Self::SetTimezone { timezone } => {
                if TZ_RE.is_match(timezone) && !timezone.contains("..") {
                    Ok(())
                } else {
                    Err(ValidationError(format!("Fuseau horaire invalide : « {timezone} ».")))
                }
            }
            Self::SetLocale { locale } => {
                if LOCALE_RE.is_match(locale) {
                    Ok(())
                } else {
                    Err(ValidationError(format!("Langue invalide : « {locale} » (ex. fr_FR.UTF-8).")))
                }
            }
            Self::SetKeyboard { layout, variant } => {
                if !KB_LAYOUT_RE.is_match(layout) {
                    return Err(ValidationError(format!("Disposition clavier invalide : « {layout} ».")));
                }
                if let Some(v) = variant
                    && !KB_VARIANT_RE.is_match(v)
                {
                    return Err(ValidationError(format!("Variante clavier invalide : « {v} ».")));
                }
                Ok(())
            }
            Self::JournalTail { unit, priority, lines } => {
                if *lines == 0 || *lines > MAX_JOURNAL_LINES {
                    return Err(ValidationError(format!("Nombre de lignes entre 1 et {MAX_JOURNAL_LINES}.")));
                }
                if let Some(u) = unit
                    && !UNIT_RE.is_match(u)
                {
                    return Err(ValidationError(format!("Nom d'unité invalide : « {u} ».")));
                }
                if let Some(p) = priority
                    && *p > 7
                {
                    return Err(ValidationError("Priorité entre 0 et 7.".into()));
                }
                Ok(())
            }
            Self::WineFixApply { app_id, fix } => {
                if !APP_ID_RE.is_match(app_id) {
                    return Err(ValidationError(format!("Identifiant d'application invalide : « {app_id} ».")));
                }
                fix.validate()
            }
            Self::WineInstall {}
            | Self::RemoteListDevices {}
            | Self::RemoteLockdown { .. }
            | Self::CleanSystem {}
            | Self::RestartService { .. }
            | Self::FailedUnits {} => Ok(()),
        }
    }

    /// `true` si l'action modifie le système (confirmation utilisateur obligatoire).
    pub fn is_mutating(&self) -> bool {
        !matches!(self, Self::RemoteListDevices {} | Self::JournalTail { .. } | Self::FailedUnits {})
    }

    /// Classe polkit à vérifier pour l'appelant.
    pub fn polkit_class(&self) -> PolkitClass {
        match self {
            Self::RemoteListDevices {} | Self::JournalTail { .. } | Self::FailedUnits {} => PolkitClass::Read,
            Self::PackagesInstall { .. } | Self::PackagesRemove { .. } => PolkitClass::Packages,
            Self::WineInstall {} | Self::WineFixApply { .. } => PolkitClass::Wine,
            Self::RemoteAddDevice { .. } | Self::RemoteRevokeDevice { .. } | Self::RemoteLockdown { .. } => {
                PolkitClass::Remote
            }
            Self::SetTimezone { .. }
            | Self::SetLocale { .. }
            | Self::SetKeyboard { .. }
            | Self::CleanSystem {}
            | Self::RestartService { .. } => PolkitClass::System,
        }
    }

    /// Description courte en français, affichée dans les dialogues de confirmation.
    pub fn describe_fr(&self) -> String {
        match self {
            Self::PackagesInstall { packages } => format!("Installer : {}", packages.join(", ")),
            Self::PackagesRemove { packages } => format!("Désinstaller : {}", packages.join(", ")),
            Self::WineInstall {} => "Installer Wine (compatibilité applications Windows)".into(),
            Self::RemoteAddDevice { name } => format!("Autoriser un nouvel appareil distant « {name} » (WireGuard)"),
            Self::RemoteRevokeDevice { name } => format!("Révoquer l'appareil distant « {name} »"),
            Self::RemoteListDevices {} => "Lister les appareils distants".into(),
            Self::RemoteLockdown { enabled: true } => "Limiter SSH au tunnel WireGuard".into(),
            Self::RemoteLockdown { enabled: false } => "Rouvrir SSH sur Internet (clés uniquement)".into(),
            Self::SetTimezone { timezone } => format!("Changer le fuseau horaire en {timezone}"),
            Self::SetLocale { locale } => format!("Changer la langue du système en {locale}"),
            Self::SetKeyboard { layout, variant } => match variant {
                Some(v) => format!("Changer le clavier en {layout} ({v})"),
                None => format!("Changer le clavier en {layout}"),
            },
            Self::CleanSystem {} => "Nettoyer les caches et anciens journaux".into(),
            Self::RestartService { service } => format!("Redémarrer le service {}", service.unit()),
            Self::JournalTail { unit, lines, .. } => match unit {
                Some(u) => format!("Lire les {lines} dernières lignes du journal de {u}"),
                None => format!("Lire les {lines} dernières lignes du journal système"),
            },
            Self::FailedUnits {} => "Lister les services en échec".into(),
            Self::WineFixApply { app_id, fix } => format!("Appliquer à « {app_id} » : {}", fix.describe_fr()),
        }
    }
}

/// Résultat d'une action du broker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ActionResult {
    pub ok: bool,
    /// Message en français pour l'utilisateur (et transmissible au modèle).
    pub message: String,
    /// Données structurées transmissibles au modèle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    /// Données **réservées à l'utilisateur** (ex. configuration WireGuard avec clé privée).
    /// Ne jamais les inclure dans un résultat d'outil envoyé à un modèle ni dans un journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_only: Option<serde_json::Value>,
}

impl ActionResult {
    pub fn ok(message: impl Into<String>) -> Self {
        Self { ok: true, message: message.into(), ..Default::default() }
    }
    pub fn err(message: impl Into<String>) -> Self {
        Self { ok: false, message: message.into(), ..Default::default() }
    }
    /// Version expurgée, sûre pour le modèle (sans `user_only`).
    pub fn for_model(&self) -> serde_json::Value {
        serde_json::json!({ "ok": self.ok, "message": self.message, "data": self.data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_shell_injection_in_package_names() {
        for bad in ["vim; rm -rf /", "$(reboot)", "-o", "../x", "Vim", ""] {
            let a = BrokerAction::PackagesInstall { packages: vec![bad.into()] };
            assert!(a.validate().is_err(), "{bad} aurait dû être refusé");
        }
        let ok =
            BrokerAction::PackagesInstall { packages: vec!["gimp".into(), "libreoffice-writer".into(), "g++".into()] };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn protects_essential_packages() {
        let a = BrokerAction::PackagesRemove { packages: vec!["openssh-server".into()] };
        assert!(a.validate().is_err());
    }

    #[test]
    fn unknown_fields_and_actions_are_rejected() {
        assert!(serde_json::from_str::<BrokerAction>(r#"{"action":"shell","cmd":"id"}"#).is_err());
        assert!(serde_json::from_str::<BrokerAction>(r#"{"action":"clean_system","extra":1}"#).is_err());
        let a: BrokerAction = serde_json::from_str(r#"{"action":"packages_install","packages":["gimp"]}"#).unwrap();
        assert_eq!(a.polkit_class(), PolkitClass::Packages);
        assert!(a.is_mutating());
    }

    #[test]
    fn timezone_and_locale_validation() {
        assert!(BrokerAction::SetTimezone { timezone: "Europe/Paris".into() }.validate().is_ok());
        assert!(BrokerAction::SetTimezone { timezone: "../../etc/shadow".into() }.validate().is_err());
        assert!(BrokerAction::SetLocale { locale: "fr_FR.UTF-8".into() }.validate().is_ok());
        assert!(BrokerAction::SetLocale { locale: "fr_FR".into() }.validate().is_err());
    }

    #[test]
    fn user_only_never_reaches_model() {
        let mut r = ActionResult::ok("ajouté");
        r.user_only = Some(serde_json::json!({"private_key": "secret"}));
        assert!(!r.for_model().to_string().contains("secret"));
    }
}
