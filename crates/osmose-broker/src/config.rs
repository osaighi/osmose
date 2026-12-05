//! Emplacements utilisés par le broker et lecture de `/etc/osmose/osmose.toml`.
//!
//! Tous les chemins sont regroupés dans [`Config`] pour que les tests puissent travailler
//! dans un répertoire temporaire ([`Config::under`]) ; le binaire utilise [`Config::system`].

use std::ffi::CString;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};

use osmose_proto::paths;
use serde::Deserialize;

#[derive(Debug, Clone)]
pub struct Config {
    /// `/var/lib/osmose/wireguard` (0700) : clé serveur, registre des appareils.
    pub wireguard_dir: PathBuf,
    /// `/etc/wireguard/wg0.conf` (0600), régénéré à chaque changement.
    pub wg_conf: PathBuf,
    /// `/etc/osmose/osmose.toml` (section `[remote]`, clé `endpoint`).
    pub system_config: PathBuf,
    /// `/etc/osmose/nftables.d/ssh.nft` (table `inet osmose_ssh`).
    pub ssh_nft: PathBuf,
    /// `/etc/nftables.conf` (rechargé avec `nft -f`).
    pub nftables_conf: PathBuf,
    /// `/usr/share/osmose/wine-sources.toml`.
    pub wine_sources: PathBuf,
    /// `/usr/share/zoneinfo`.
    pub zoneinfo_dir: PathBuf,
    /// `/etc/locale.gen`.
    pub locale_gen: PathBuf,
    /// `/usr/share/i18n/SUPPORTED` (liste des langues générables).
    pub supported_locales: PathBuf,
    /// `/var/lib/apt/lists` (fraîcheur des index apt).
    pub apt_lists_dir: PathBuf,
    /// `/var/cache/osmose` (0700) : téléchargements temporaires (paquets Wine).
    pub cache_dir: PathBuf,
    /// Système de fichiers dont on mesure l'espace libre (`/`).
    pub disk_root: PathBuf,
    /// Adresse IPv4 source de la route par défaut (remplaçable dans les tests).
    pub primary_ipv4: fn() -> Option<Ipv4Addr>,
    /// L'utilisateur `uid` peut-il lire lui-même le journal système ? (remplaçable dans les tests)
    pub journal_reader: fn(u32) -> bool,
}

impl Config {
    /// Chemins réels du système.
    pub fn system() -> Self {
        Self {
            wireguard_dir: PathBuf::from(paths::WIREGUARD_DIR),
            wg_conf: PathBuf::from(format!("/etc/wireguard/{}.conf", paths::WG_INTERFACE)),
            system_config: PathBuf::from(paths::SYSTEM_CONFIG),
            ssh_nft: PathBuf::from("/etc/osmose/nftables.d/ssh.nft"),
            nftables_conf: PathBuf::from("/etc/nftables.conf"),
            wine_sources: PathBuf::from(paths::WINE_SOURCES),
            zoneinfo_dir: PathBuf::from("/usr/share/zoneinfo"),
            locale_gen: PathBuf::from("/etc/locale.gen"),
            supported_locales: PathBuf::from("/usr/share/i18n/SUPPORTED"),
            apt_lists_dir: PathBuf::from("/var/lib/apt/lists"),
            cache_dir: PathBuf::from("/var/cache/osmose"),
            disk_root: PathBuf::from("/"),
            primary_ipv4: detect_primary_ipv4,
            journal_reader: user_can_read_journal,
        }
    }

    /// Mêmes chemins, mais sous `root` (tests).
    pub fn under(root: &Path) -> Self {
        let sys = Self::system();
        let re = |p: &Path| root.join(p.strip_prefix("/").unwrap_or(p));
        Self {
            wireguard_dir: re(&sys.wireguard_dir),
            wg_conf: re(&sys.wg_conf),
            system_config: re(&sys.system_config),
            ssh_nft: re(&sys.ssh_nft),
            nftables_conf: re(&sys.nftables_conf),
            wine_sources: re(&sys.wine_sources),
            zoneinfo_dir: re(&sys.zoneinfo_dir),
            locale_gen: re(&sys.locale_gen),
            supported_locales: re(&sys.supported_locales),
            apt_lists_dir: re(&sys.apt_lists_dir),
            cache_dir: re(&sys.cache_dir),
            disk_root: root.to_path_buf(),
            primary_ipv4: || None,
            // Refus par défaut : chaque test qui lit le journal l'autorise explicitement.
            journal_reader: |_| false,
        }
    }

    pub fn server_key(&self) -> PathBuf {
        self.wireguard_dir.join("server.key")
    }

    pub fn server_pub(&self) -> PathBuf {
        self.wireguard_dir.join("server.pub")
    }

    pub fn devices_file(&self) -> PathBuf {
        self.wireguard_dir.join("devices.toml")
    }

    /// Horodatage du dernier `apt-get update` réussi lancé par le broker.
    pub fn apt_update_stamp(&self) -> PathBuf {
        self.cache_dir.join("apt-update.stamp")
    }

    /// Horodatage d'apt (`/var/lib/apt/periodic/update-success-stamp`), s'il est configuré.
    pub fn apt_periodic_stamp(&self) -> PathBuf {
        self.apt_lists_dir.parent().unwrap_or(&self.apt_lists_dir).join("periodic/update-success-stamp")
    }
}

/// Adresse source choisie par le noyau pour joindre Internet (route par défaut).
///
/// `connect()` sur une socket UDP ne fait qu'une recherche de route : aucun paquet n'est
/// envoyé. 192.0.2.1 (TEST-NET-1) n'est jamais contacté.
pub fn detect_primary_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

/// Groupes dont les membres lisent le journal système eux-mêmes (ACL des fichiers de
/// journald sous Debian : `adm`, `systemd-journal`), plus `osmose-admin`, qui a déjà tous
/// les droits du broker.
pub const JOURNAL_GROUPS: &[&str] = &["osmose-admin", "adm", "systemd-journal"];

/// Vrai si `uid` est root ou si l'utilisateur appartient (groupe principal ou supplémentaire,
/// selon NSS, comme `subject.isInGroup()` de polkit) à l'un des [`JOURNAL_GROUPS`].
/// Toute erreur de résolution vaut refus.
pub fn user_can_read_journal(uid: u32) -> bool {
    use nix::unistd::{Group, Uid, User, getgrouplist};
    if uid == 0 {
        return true;
    }
    let Ok(Some(user)) = User::from_uid(Uid::from_raw(uid)) else {
        return false;
    };
    let Ok(name) = CString::new(user.name.as_bytes()) else {
        return false;
    };
    let Ok(groups) = getgrouplist(&name, user.gid) else {
        return false;
    };
    JOURNAL_GROUPS.iter().any(|g| matches!(Group::from_name(g), Ok(Some(gr)) if groups.contains(&gr.gid)))
}

/// Partie de `/etc/osmose/osmose.toml` lue par le broker (les autres clés sont ignorées :
/// le fichier est partagé avec d'autres composants).
#[derive(Debug, Default, Deserialize)]
struct SystemToml {
    #[serde(default)]
    remote: RemoteSection,
}

#[derive(Debug, Default, Deserialize)]
struct RemoteSection {
    endpoint: Option<String>,
}

/// `remote.endpoint` de la configuration système, s'il est défini et non vide.
/// Un fichier absent n'est pas une erreur ; un fichier illisible ou invalide en est une.
pub fn remote_endpoint(cfg: &Config) -> Result<Option<String>, String> {
    let text = match std::fs::read_to_string(&cfg.system_config) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!("Lecture de {} impossible : {e}", cfg.system_config.display()));
        }
    };
    let parsed: SystemToml =
        toml::from_str(&text).map_err(|e| format!("{} invalide : {}", cfg.system_config.display(), e.message()))?;
    Ok(parsed.remote.endpoint.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn under_rebases_every_path() {
        let c = Config::under(Path::new("/tmp/x"));
        assert_eq!(c.wg_conf, Path::new("/tmp/x/etc/wireguard/wg0.conf"));
        assert_eq!(c.devices_file(), Path::new("/tmp/x/var/lib/osmose/wireguard/devices.toml"));
        assert_eq!(c.ssh_nft, Path::new("/tmp/x/etc/osmose/nftables.d/ssh.nft"));
        assert_eq!((c.primary_ipv4)(), None);
        assert!(!(c.journal_reader)(0), "refus par défaut dans les tests");
    }

    #[test]
    fn journal_readers_are_root_or_members_of_the_journal_groups() {
        assert!(user_can_read_journal(0));
        // `nobody` (65534) n'appartient à aucun de ces groupes ; un uid inconnu est refusé.
        assert!(!user_can_read_journal(65534));
        assert!(!user_can_read_journal(4_000_000_000));
        // Un utilisateur réel du groupe `adm`, s'il en existe un ici (ex. syslog sur Ubuntu).
        if let Ok(Some(adm)) = nix::unistd::Group::from_name("adm") {
            for member in &adm.mem {
                if let Ok(Some(u)) = nix::unistd::User::from_name(member) {
                    assert!(user_can_read_journal(u.uid.as_raw()), "{member}");
                }
            }
        }
    }

    #[test]
    fn endpoint_from_system_config() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::under(dir.path());
        assert_eq!(remote_endpoint(&cfg).unwrap(), None);
        std::fs::create_dir_all(cfg.system_config.parent().unwrap()).unwrap();
        std::fs::write(&cfg.system_config, "[ai]\nx = 1\n[remote]\nendpoint = \" vps.example.org:51820 \"\n").unwrap();
        assert_eq!(remote_endpoint(&cfg).unwrap().as_deref(), Some("vps.example.org:51820"));
        std::fs::write(&cfg.system_config, "[remote]\nendpoint = \"\"\n").unwrap();
        assert_eq!(remote_endpoint(&cfg).unwrap(), None);
        std::fs::write(&cfg.system_config, "[remote\n").unwrap();
        assert!(remote_endpoint(&cfg).is_err());
    }
}
