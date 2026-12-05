//! Emplacements des fichiers d'Osmose.
//!
//! Les chemins utilisateur suivent la spécification XDG (repli sur `$HOME/...`).
//! Aucun fichier n'est créé ici : ces fonctions ne font que calculer des chemins.

use std::env;
use std::path::PathBuf;

/// Préfixe utilisé pour les répertoires (`/etc/osmose`, `~/.config/osmose`, …).
pub const PREFIX: &str = "osmose";

// ---------------------------------------------------------------- système

/// Configuration système (lecture seule pour les utilisateurs).
pub const SYSTEM_CONFIG: &str = "/etc/osmose/osmose.toml";
/// Données système persistantes (root).
pub const STATE_DIR: &str = "/var/lib/osmose";
/// Identifiant opaque de la machine pour « Sign in with ChatGPT » (`ext_agent_host_id`).
/// Généré au premier démarrage (`osmose-firstboot`), jamais figé dans l'image.
/// Format : `urn:uuid:<uuid v4>`. Lisible par tous (ce n'est pas un secret).
pub const AGENT_HOST_ID: &str = "/var/lib/osmose/agent-host-id";
/// Répertoire WireGuard géré par le broker (clé serveur, pairs).
pub const WIREGUARD_DIR: &str = "/var/lib/osmose/wireguard";
/// Clé privée du serveur WireGuard (0600), créée au premier démarrage.
pub const WG_SERVER_KEY: &str = "/var/lib/osmose/wireguard/server.key";
/// Clé publique du serveur WireGuard (0644).
pub const WG_SERVER_PUB: &str = "/var/lib/osmose/wireguard/server.pub";
/// Registre des appareils distants (TOML, sans clé privée).
pub const REMOTE_DEVICES: &str = "/var/lib/osmose/wireguard/devices.toml";
/// Données partagées installées par le paquet.
pub const SHARE_DIR: &str = "/usr/share/osmose";
/// Prompt système ajouté à Claude Code en mode « Claude (abonnement) ».
pub const CLAUDE_SYSTEM_PROMPT: &str = "/usr/share/osmose/claude-system.md";
/// Sources épinglées des paquets Wine (URL + SHA-256 par architecture).
pub const WINE_SOURCES: &str = "/usr/share/osmose/wine-sources.toml";
/// Binaires Osmose.
pub const BIN_OSMOSED: &str = "/usr/bin/osmosed";
pub const BIN_OSM: &str = "/usr/bin/osm";
pub const BIN_SHELL: &str = "/usr/bin/osmose-shell";
pub const BIN_MCP: &str = "/usr/bin/osmose-mcp";
pub const BIN_WINRUN: &str = "/usr/bin/osmose-winrun";
/// Groupe autorisé à demander des actions système modifiantes (polkit).
pub const ADMIN_GROUP: &str = "osmose-admin";
/// Groupe autorisé à ouvrir une session RDP.
pub const REMOTE_GROUP: &str = "osmose-remote";
/// Sous-réseau WireGuard d'Osmose (serveur = .1).
pub const WG_SUBNET: &str = "10.77.0.0/24";
pub const WG_SERVER_ADDR: &str = "10.77.0.1";
pub const WG_PORT: u16 = 51820;
pub const WG_INTERFACE: &str = "wg0";

// ---------------------------------------------------------------- utilisateur

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/root"))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match env::var_os(var) {
        Some(v) if !v.is_empty() && PathBuf::from(&v).is_absolute() => PathBuf::from(v),
        _ => home().join(fallback),
    }
}

/// `~/.config/osmose`
pub fn user_config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join(PREFIX)
}

/// `~/.local/share/osmose`
pub fn user_data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share").join(PREFIX)
}

/// `~/.local/state/osmose`
pub fn user_state_dir() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join(PREFIX)
}

/// Profil utilisateur (TOML, voir [`crate::profile::Profile`]).
pub fn profile_file() -> PathBuf {
    user_config_dir().join("profile.toml")
}

/// Choix du fournisseur actif et réglages IA non secrets (TOML).
pub fn ai_settings_file() -> PathBuf {
    user_config_dir().join("ai.toml")
}

/// Répertoire des identifiants (0700). Un fichier par fournisseur, 0600,
/// chiffré avec `systemd-creds --user` quand c'est possible.
pub fn credentials_dir() -> PathBuf {
    user_config_dir().join("credentials")
}

/// Préfixes Wine (un par application).
pub fn wine_prefixes_dir() -> PathBuf {
    user_data_dir().join("wine")
}

/// Recettes de correctifs Wine mémorisées (un TOML par application).
pub fn wine_recipes_dir() -> PathBuf {
    user_data_dir().join("wine-recipes")
}

/// Journaux d'exécution des applications Windows.
pub fn wine_logs_dir() -> PathBuf {
    user_state_dir().join("wine-logs")
}

/// Configuration MCP générée pour Claude Code (pointe vers `osmose-mcp`).
pub fn claude_mcp_config() -> PathBuf {
    user_config_dir().join("claude-mcp.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_dirs_end_with_prefix() {
        assert!(user_config_dir().ends_with("osmose"));
        assert!(user_data_dir().ends_with("osmose"));
        assert!(profile_file().ends_with("osmose/profile.toml"));
    }
}
