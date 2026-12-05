//! Accès distant : appareils WireGuard et verrouillage de SSH.
//!
//! - `/var/lib/osmose/wireguard/` (0700) : `server.key` (0600), `server.pub` (0644),
//!   `devices.toml` (0600 : nom, clé publique, IP, date ; **aucune clé privée**) ;
//! - `/etc/wireguard/wg0.conf` (0600) est régénéré depuis le registre à chaque changement,
//!   puis appliqué à chaud (`wg-quick strip` → fichier temporaire 0600 → `wg syncconf`),
//!   ou par `systemctl enable --now wg-quick@wg0.service` si l'interface est absente ;
//! - la clé privée d'un nouvel appareil n'existe qu'en mémoire, le temps de produire sa
//!   configuration (renvoyée dans `user_only`, jamais conservée ni journalisée) ;
//! - `/etc/osmose/nftables.d/ssh.nft` : table `inet osmose_ssh` (contrat avec l'image).

use std::collections::HashMap;
use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;
use std::time::Duration;

use osmose_proto::broker::{ActionResult, BrokerAction};
use osmose_proto::paths::{WG_INTERFACE, WG_PORT, WG_SERVER_ADDR};
use qrcode::render::{svg, unicode};
use qrcode::{EcLevel, QrCode};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Ctx;
use crate::config::{self, Config};
use crate::fsutil::{self, wipe};
use crate::runner::{Cmd, bin};
use crate::timefmt;

const WG_TIMEOUT: Duration = Duration::from_secs(30);
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(90);
const FIRST_HOST: u8 = 2;
const LAST_HOST: u8 = 254;

/// `ssh.nft` quand SSH est limité au tunnel.
pub const SSH_NFT_LOCKED: &str = "# Géré par osmose-broker (action remote_lockdown). Ne pas modifier à la main.\n\
# SSH (22/tcp) n'est accepté que par le tunnel WireGuard (wg0) et la boucle locale.\n\
table inet osmose_ssh {\n\
\tchain input {\n\
\t\ttype filter hook input priority -10; policy accept;\n\
\t\tiifname \"lo\" accept\n\
\t\tiifname != \"wg0\" tcp dport 22 drop\n\
\t}\n\
}\n";

/// `ssh.nft` quand SSH est public (table vide, même contenu que celui d'osmose-firstboot).
pub const SSH_NFT_OPEN: &str = "# Géré par osmose-broker (action remote_lockdown). Table vide = SSH public (clés uniquement).\n\
table inet osmose_ssh {\n\
}\n";

static HOSTNAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?)*\.?$")
        .unwrap()
});

/// Appareil autorisé (registre `devices.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    pub public_key: String,
    pub ip: Ipv4Addr,
    pub created_at: String,
}

/// Registre des appareils.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    #[serde(default, rename = "device")]
    pub devices: Vec<Device>,
}

const REGISTRY_HEADER: &str = "# Appareils WireGuard autorisés (géré par osmose-broker ; aucune clé privée ici).\n\
# Ne pas modifier à la main : utilisez « osm remote … » ou l'assistant.\n\n";

/// Clé WireGuard au format base64 (32 octets → 44 caractères terminés par « = »).
pub fn is_valid_key(k: &str) -> bool {
    k.len() == 44
        && k.ends_with('=')
        && k.as_bytes()[..43].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
}

fn subnet_prefix() -> [u8; 3] {
    let o = WG_SERVER_ADDR.parse::<Ipv4Addr>().map(|a| a.octets()).unwrap_or([10, 77, 0, 1]);
    [o[0], o[1], o[2]]
}

fn host_ip(n: u8) -> Ipv4Addr {
    let p = subnet_prefix();
    Ipv4Addr::new(p[0], p[1], p[2], n)
}

fn in_client_range(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[..3] == subnet_prefix() && (FIRST_HOST..=LAST_HOST).contains(&o[3])
}

fn validate_registry(reg: &Registry) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    let mut keys = std::collections::HashSet::new();
    let mut ips = std::collections::HashSet::new();
    for d in &reg.devices {
        let ok = BrokerAction::RemoteAddDevice { name: d.name.clone() }.validate().is_ok()
            && is_valid_key(&d.public_key)
            && in_client_range(d.ip)
            && names.insert(d.name.as_str())
            && keys.insert(d.public_key.as_str())
            && ips.insert(d.ip);
        if !ok {
            return Err(format!("Registre des appareils corrompu (entrée « {} »).", crate::log::single_line(&d.name)));
        }
    }
    Ok(())
}

/// Charge le registre (vide s'il n'existe pas).
pub fn load_registry(cfg: &Config) -> Result<Registry, String> {
    let path = cfg.devices_file();
    let text = fsutil::read_opt(&path).map_err(|e| format!("Lecture de {} impossible : {e}.", path.display()))?;
    let Some(text) = text else {
        return Ok(Registry::default());
    };
    let reg: Registry =
        toml::from_str(&text).map_err(|e| format!("Registre des appareils illisible : {}", e.message()))?;
    validate_registry(&reg)?;
    Ok(reg)
}

fn save_registry(cfg: &Config, reg: &Registry) -> Result<(), String> {
    fsutil::ensure_dir(&cfg.wireguard_dir, 0o700).map_err(|e| format!("Répertoire WireGuard inaccessible : {e}."))?;
    let body = toml::to_string(reg).map_err(|e| format!("Registre des appareils : {e}"))?;
    fsutil::write_atomic(&cfg.devices_file(), format!("{REGISTRY_HEADER}{body}").as_bytes(), 0o600)
        .map_err(|e| format!("Écriture du registre des appareils impossible : {e}."))
}

/// Première adresse libre du tunnel.
pub fn allocate_ip(reg: &Registry) -> Option<Ipv4Addr> {
    (FIRST_HOST..=LAST_HOST).map(host_ip).find(|ip| !reg.devices.iter().any(|d| d.ip == *ip))
}

fn wg_genkey(ctx: &Ctx<'_>) -> Result<String, String> {
    let mut out = ctx.run(&Cmd::new(bin::WG, ["genkey"]).timeout(WG_TIMEOUT));
    let key = std::mem::take(&mut out.stdout);
    let trimmed = key.trim().to_string();
    wipe(key);
    if out.success() && is_valid_key(&trimmed) {
        Ok(trimmed)
    } else {
        wipe(trimmed);
        Err(format!("Génération de clé WireGuard impossible ({}).", out.failure_fr()))
    }
}

fn wg_pubkey(ctx: &Ctx<'_>, private: &str) -> Result<String, String> {
    let out = ctx.run(&Cmd::new(bin::WG, ["pubkey"]).stdin(format!("{private}\n").into_bytes()).timeout(WG_TIMEOUT));
    let key = out.stdout.trim().to_string();
    if out.success() && is_valid_key(&key) {
        Ok(key)
    } else {
        Err(format!("Calcul de clé publique WireGuard impossible ({}).", out.failure_fr()))
    }
}

/// Clé privée et publique du serveur (créées si absentes).
pub fn ensure_server_key(ctx: &Ctx<'_>) -> Result<(String, String), String> {
    let cfg = ctx.cfg;
    fsutil::ensure_dir(&cfg.wireguard_dir, 0o700).map_err(|e| format!("Répertoire WireGuard inaccessible : {e}."))?;
    let key_path = cfg.server_key();
    let existing = fsutil::read_opt(&key_path).map_err(|e| format!("Clé du serveur illisible : {e}."))?;
    let private = match existing.map(|s| {
        let t = s.trim().to_string();
        wipe(s);
        t
    }) {
        Some(k) if is_valid_key(&k) => k,
        Some(k) if !k.is_empty() => {
            wipe(k);
            return Err("La clé WireGuard du serveur est invalide : intervention manuelle nécessaire.".into());
        }
        _ => {
            let k = wg_genkey(ctx)?;
            fsutil::write_atomic(&key_path, format!("{k}\n").as_bytes(), 0o600)
                .map_err(|e| format!("Écriture de la clé du serveur impossible : {e}."))?;
            k
        }
    };
    let public = wg_pubkey(ctx, &private)?;
    let pub_path = cfg.server_pub();
    if fsutil::read_opt(&pub_path).ok().flatten().map(|s| s.trim().to_string()).as_deref() != Some(public.as_str()) {
        fsutil::write_atomic(&pub_path, format!("{public}\n").as_bytes(), 0o644)
            .map_err(|e| format!("Écriture de la clé publique du serveur impossible : {e}."))?;
    }
    Ok((private, public))
}

/// Configuration de `wg0` (serveur) générée depuis le registre.
pub fn render_server_conf(server_private: &str, reg: &Registry) -> String {
    let mut s = format!(
        "# Généré par osmose-broker depuis /var/lib/osmose/wireguard/devices.toml.\n\
         # Ne pas modifier à la main : ajoutez ou révoquez les appareils avec « osm remote … ».\n\
         [Interface]\nAddress = {WG_SERVER_ADDR}/24\nListenPort = {WG_PORT}\nPrivateKey = {server_private}\n"
    );
    for d in &reg.devices {
        s.push_str(&format!(
            "\n# {} (ajouté le {})\n[Peer]\nPublicKey = {}\nAllowedIPs = {}/32\n",
            d.name, d.created_at, d.public_key, d.ip
        ));
    }
    s
}

fn write_server_conf(cfg: &Config, conf: String) -> Result<(), String> {
    if let Some(dir) = cfg.wg_conf.parent() {
        fsutil::ensure_dir(dir, 0o700).map_err(|e| format!("Répertoire {} inaccessible : {e}.", dir.display()))?;
    }
    let r = fsutil::write_atomic(&cfg.wg_conf, conf.as_bytes(), 0o600)
        .map_err(|e| format!("Écriture de {} impossible : {e}.", cfg.wg_conf.display()));
    wipe(conf);
    r
}

/// L'interface `wg0` existe-t-elle ?
pub fn interface_up(ctx: &Ctx<'_>) -> bool {
    ctx.run(&Cmd::new(bin::WG, ["show", WG_INTERFACE, "public-key"]).timeout(WG_TIMEOUT)).success()
}

/// Applique `wg0.conf` sans couper les connexions existantes.
pub fn apply_live(ctx: &Ctx<'_>) -> Result<(), String> {
    if interface_up(ctx) {
        let wg_conf = ctx.cfg.wg_conf.to_string_lossy().into_owned();
        let mut strip = ctx.run(&Cmd::new(bin::WG_QUICK, ["strip".to_string(), wg_conf]).timeout(WG_TIMEOUT));
        let stripped = std::mem::take(&mut strip.stdout);
        if !strip.success() {
            wipe(stripped);
            return Err(format!("wg-quick strip : {}", strip.failure_fr()));
        }
        // Fichier temporaire 0600 dans le répertoire 0700 du broker (contient la clé privée).
        let tmp = tempfile::Builder::new().prefix(".syncconf-").suffix(".conf").tempfile_in(&ctx.cfg.wireguard_dir);
        let mut tmp = match tmp {
            Ok(t) => t,
            Err(e) => {
                wipe(stripped);
                return Err(format!("fichier temporaire : {e}"));
            }
        };
        let written = tmp.write_all(stripped.as_bytes()).and_then(|_| tmp.flush());
        wipe(stripped);
        written.map_err(|e| format!("fichier temporaire : {e}"))?;
        let path = tmp.path().to_string_lossy().into_owned();
        let out =
            ctx.run(&Cmd::new(bin::WG, ["syncconf".to_string(), WG_INTERFACE.to_string(), path]).timeout(WG_TIMEOUT));
        drop(tmp);
        if out.success() { Ok(()) } else { Err(format!("wg syncconf : {}", out.failure_fr())) }
    } else {
        let unit = format!("wg-quick@{WG_INTERFACE}.service");
        let out = ctx.run(
            &Cmd::new(bin::SYSTEMCTL, ["enable".to_string(), "--now".to_string(), unit]).timeout(SYSTEMCTL_TIMEOUT),
        );
        if out.success() {
            Ok(())
        } else {
            Err(format!("démarrage de wg-quick@{WG_INTERFACE} : {}", out.failure_fr()))
        }
    }
}

/// Normalise `remote.endpoint` en `hôte:port` (refuse tout caractère inattendu).
pub fn normalize_endpoint(raw: &str) -> Result<String, String> {
    let bad =
        || format!("remote.endpoint invalide dans /etc/osmose/osmose.toml : « {} ».", crate::log::single_line(raw));
    let raw = raw.trim();
    let parse_port = |p: &str| p.parse::<u16>().ok().filter(|p| *p != 0);
    if let Some(rest) = raw.strip_prefix('[') {
        let (addr, tail) = rest.split_once(']').ok_or_else(bad)?;
        let ip: Ipv6Addr = addr.parse().map_err(|_| bad())?;
        let port = match tail {
            "" => WG_PORT,
            t => t.strip_prefix(':').and_then(parse_port).ok_or_else(bad)?,
        };
        return Ok(format!("[{ip}]:{port}"));
    }
    if let Ok(ip) = raw.parse::<Ipv6Addr>() {
        return Ok(format!("[{ip}]:{WG_PORT}"));
    }
    let (host, port) = match raw.rsplit_once(':') {
        Some((h, p)) => (h, parse_port(p).ok_or_else(bad)?),
        None => (raw, WG_PORT),
    };
    if host.parse::<Ipv4Addr>().is_ok() || (host.len() <= 253 && HOSTNAME_RE.is_match(host)) {
        Ok(format!("{host}:{port}"))
    } else {
        Err(bad())
    }
}

fn is_non_public(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private() || ip.is_link_local() || ip.is_loopback() || (o[0] == 100 && (64..128).contains(&o[1]))
}

/// Point d'accès à écrire dans la configuration client, et avertissement éventuel.
fn resolve_endpoint(cfg: &Config) -> Result<(String, Option<String>), String> {
    if let Some(ep) = config::remote_endpoint(cfg)? {
        return Ok((normalize_endpoint(&ep)?, None));
    }
    let ip = (cfg.primary_ipv4)().ok_or_else(|| {
        "Adresse publique du serveur introuvable : définissez remote.endpoint dans /etc/osmose/osmose.toml.".to_string()
    })?;
    let warning = is_non_public(ip).then(|| {
        format!(
            "l'adresse détectée {ip} est privée ; si le serveur est derrière un NAT, définissez remote.endpoint dans /etc/osmose/osmose.toml puis recréez l'appareil"
        )
    });
    Ok((format!("{ip}:{WG_PORT}"), warning))
}

/// Configuration WireGuard du client.
pub fn render_client_conf(client_private: &str, ip: Ipv4Addr, server_public: &str, endpoint: &str) -> String {
    format!(
        "[Interface]\nPrivateKey = {client_private}\nAddress = {ip}/32\n\n[Peer]\nPublicKey = {server_public}\nEndpoint = {endpoint}\nAllowedIPs = {WG_SERVER_ADDR}/32\nPersistentKeepalive = 25\n"
    )
}

/// QR codes de la configuration : texte (demi-blocs Unicode, prévu pour un terminal à fond
/// sombre comme `qrencode -t UTF8`) et SVG.
pub fn render_qr(text: &str) -> Result<(String, String), String> {
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M)
        .map_err(|e| format!("QR code impossible : {e:?}"))?;
    let utf8 = code
        .render::<unicode::Dense1x2>()
        .dark_color(unicode::Dense1x2::Light)
        .light_color(unicode::Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    let svg = code.render::<svg::Color<'_>>().min_dimensions(256, 256).quiet_zone(true).build();
    Ok((utf8, svg))
}

/// SSH est-il actuellement limité au tunnel ?
pub fn lockdown_active(cfg: &Config) -> bool {
    fsutil::read_opt(&cfg.ssh_nft).ok().flatten().is_some_and(|s| s.contains("tcp dport 22") && s.contains("drop"))
}

/// Dernières poignées de main : clé publique → secondes Unix (0 = jamais).
///
/// `wg show wg0 latest-handshakes` donne exactement cette information, sans la clé privée
/// de l'interface que contiendrait la première ligne de `wg show wg0 dump`.
pub fn handshakes(ctx: &Ctx<'_>) -> Option<HashMap<String, i64>> {
    let out = ctx.run(&Cmd::new(bin::WG, ["show", WG_INTERFACE, "latest-handshakes"]).timeout(WG_TIMEOUT));
    if !out.success() {
        return None;
    }
    Some(
        out.stdout
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let key = it.next()?;
                let ts = it.next()?.parse::<i64>().ok()?;
                is_valid_key(key).then(|| (key.to_string(), ts))
            })
            .collect(),
    )
}

/// Ajoute un appareil.
pub fn add_device(ctx: &Ctx<'_>, name: &str) -> ActionResult {
    match add_device_inner(ctx, name) {
        Ok(r) => r,
        Err(e) => ActionResult::err(e),
    }
}

fn add_device_inner(ctx: &Ctx<'_>, name: &str) -> Result<ActionResult, String> {
    let cfg = ctx.cfg;
    let mut reg = load_registry(cfg)?;
    if reg.devices.iter().any(|d| d.name == name) {
        return Err(format!(
            "Un appareil nommé « {name} » existe déjà. Choisissez un autre nom ou révoquez-le d'abord."
        ));
    }
    let ip = allocate_ip(&reg).ok_or("Plus aucune adresse libre dans le tunnel WireGuard.")?;
    let (endpoint, endpoint_warning) = resolve_endpoint(cfg)?;
    let (server_private, server_public) = ensure_server_key(ctx)?;
    let client_private = match wg_genkey(ctx) {
        Ok(k) => k,
        Err(e) => {
            wipe(server_private);
            return Err(e);
        }
    };
    let client_public = match wg_pubkey(ctx, &client_private) {
        Ok(k) => k,
        Err(e) => {
            wipe(server_private);
            wipe(client_private);
            return Err(e);
        }
    };
    let client_conf = render_client_conf(&client_private, ip, &server_public, &endpoint);
    wipe(client_private);
    let (qr_utf8, qr_svg) = match render_qr(&client_conf) {
        Ok(q) => q,
        Err(e) => {
            wipe(server_private);
            wipe(client_conf);
            return Err(e);
        }
    };

    let previous = reg.clone();
    reg.devices.push(Device {
        name: name.to_string(),
        public_key: client_public.clone(),
        ip,
        created_at: timefmt::now_rfc3339(),
    });
    let persisted = save_registry(cfg, &reg).and_then(|_| {
        write_server_conf(cfg, render_server_conf(&server_private, &reg)).inspect_err(|_| {
            let _ = save_registry(cfg, &previous);
        })
    });
    wipe(server_private);
    if let Err(e) = persisted {
        wipe(client_conf);
        return Err(e);
    }

    let mut message = format!(
        "Appareil « {name} » autorisé (adresse {ip} dans le tunnel). Son fichier de connexion et son QR code sont affichés à l'utilisateur uniquement."
    );
    if let Err(e) = apply_live(ctx) {
        message.push_str(&format!(
            " Attention : le tunnel n'a pas pu être mis à jour immédiatement ({e}) ; la configuration sera appliquée au prochain démarrage de wg-quick@{WG_INTERFACE}."
        ));
    }
    if let Some(w) = endpoint_warning {
        message.push_str(&format!(" Attention : {w}."));
    }
    let mut r = ActionResult::ok(message);
    r.data = Some(json!({"name": name, "ip": ip.to_string(), "public_key": client_public}));
    r.user_only = Some(json!({
        "filename": format!("osmose-{name}.conf"),
        "config": client_conf,
        "qr_utf8": qr_utf8,
        "qr_svg": qr_svg,
    }));
    Ok(r)
}

/// Révoque un appareil.
pub fn revoke_device(ctx: &Ctx<'_>, name: &str) -> ActionResult {
    let cfg = ctx.cfg;
    let mut reg = match load_registry(cfg) {
        Ok(r) => r,
        Err(e) => return ActionResult::err(e),
    };
    let Some(pos) = reg.devices.iter().position(|d| d.name == name) else {
        return ActionResult::err(format!("Aucun appareil nommé « {name} »."));
    };
    if reg.devices.len() == 1 && lockdown_active(cfg) {
        return ActionResult::err(
            "Impossible de révoquer le dernier appareil tant que SSH est limité au tunnel : vous perdriez l'accès. Désactivez d'abord le verrouillage.",
        );
    }
    let previous = reg.clone();
    let removed = reg.devices.remove(pos);
    let (server_private, _) = match ensure_server_key(ctx) {
        Ok(k) => k,
        Err(e) => return ActionResult::err(e),
    };
    let persisted = save_registry(cfg, &reg).and_then(|_| {
        write_server_conf(cfg, render_server_conf(&server_private, &reg)).inspect_err(|_| {
            let _ = save_registry(cfg, &previous);
        })
    });
    wipe(server_private);
    if let Err(e) = persisted {
        return ActionResult::err(e);
    }
    let mut message = format!("Appareil « {name} » révoqué : il ne peut plus se connecter.");
    if let Err(e) = apply_live(ctx) {
        message.push_str(&format!(" Attention : le tunnel n'a pas pu être mis à jour immédiatement ({e})."));
    }
    let mut r = ActionResult::ok(message);
    r.data = Some(json!({"name": removed.name, "ip": removed.ip.to_string(), "public_key": removed.public_key}));
    r
}

/// Liste les appareils avec leur dernière connexion.
pub fn list_devices(ctx: &Ctx<'_>) -> ActionResult {
    let reg = match load_registry(ctx.cfg) {
        Ok(r) => r,
        Err(e) => return ActionResult::err(e),
    };
    let hs = handshakes(ctx);
    let up = hs.is_some();
    let devices: Vec<serde_json::Value> = reg
        .devices
        .iter()
        .map(|d| {
            let last = hs.as_ref().and_then(|h| h.get(&d.public_key)).filter(|t| **t > 0).map(|t| timefmt::rfc3339_utc(*t));
            json!({"name": d.name, "ip": d.ip.to_string(), "public_key": d.public_key, "created_at": d.created_at, "last_handshake": last})
        })
        .collect();
    let message = if devices.is_empty() {
        "Aucun appareil distant n'est autorisé.".to_string()
    } else {
        let parts: Vec<String> = devices
            .iter()
            .map(|d| match d["last_handshake"].as_str() {
                Some(t) => format!(
                    "{} ({}, dernière connexion {t})",
                    d["name"].as_str().unwrap_or(""),
                    d["ip"].as_str().unwrap_or("")
                ),
                None => format!(
                    "{} ({}, jamais connecté)",
                    d["name"].as_str().unwrap_or(""),
                    d["ip"].as_str().unwrap_or("")
                ),
            })
            .collect();
        format!(
            "{} appareil{} autorisé{} : {}.",
            devices.len(),
            if devices.len() > 1 { "s" } else { "" },
            if devices.len() > 1 { "s" } else { "" },
            parts.join(", ")
        )
    };
    let mut r =
        ActionResult::ok(if up { message } else { format!("{message} (Le tunnel {WG_INTERFACE} est inactif.)") });
    r.data = Some(json!({"devices": devices, "interface_up": up, "ssh_lockdown": lockdown_active(ctx.cfg)}));
    r
}

/// Limite (ou rouvre) SSH au tunnel WireGuard.
pub fn lockdown(ctx: &Ctx<'_>, enabled: bool) -> ActionResult {
    let cfg = ctx.cfg;
    if enabled {
        let reg = match load_registry(cfg) {
            Ok(r) => r,
            Err(e) => return ActionResult::err(e),
        };
        if reg.devices.is_empty() {
            return ActionResult::err(
                "Aucun appareil WireGuard n'est autorisé : limiter SSH au tunnel vous couperait l'accès. Ajoutez d'abord un appareil.",
            );
        }
        let Some(hs) = handshakes(ctx) else {
            return ActionResult::err(format!(
                "Le tunnel WireGuard ({WG_INTERFACE}) n'est pas actif : limiter SSH vous couperait l'accès."
            ));
        };
        if !reg.devices.iter().any(|d| hs.get(&d.public_key).is_some_and(|t| *t > 0)) {
            return ActionResult::err(
                "Aucun appareil ne s'est encore connecté par le tunnel WireGuard : connectez-vous d'abord une fois par le tunnel pour vérifier qu'il fonctionne.",
            );
        }
    }
    let previous = fsutil::read_opt(&cfg.ssh_nft).ok().flatten();
    let content = if enabled { SSH_NFT_LOCKED } else { SSH_NFT_OPEN };
    if let Some(dir) = cfg.ssh_nft.parent()
        && let Err(e) = fsutil::ensure_dir(dir, 0o755)
    {
        return ActionResult::err(format!("Répertoire {} inaccessible : {e}.", dir.display()));
    }
    if let Err(e) = fsutil::write_atomic(&cfg.ssh_nft, content.as_bytes(), 0o644) {
        return ActionResult::err(format!("Écriture de {} impossible : {e}.", cfg.ssh_nft.display()));
    }
    let reload = || {
        ctx.run(
            &Cmd::new(bin::NFT, ["-f".to_string(), cfg.nftables_conf.to_string_lossy().into_owned()])
                .timeout(Duration::from_secs(60)),
        )
    };
    let out = reload();
    if !out.success() {
        let restore = previous.as_deref().unwrap_or(SSH_NFT_OPEN);
        let _ = fsutil::write_atomic(&cfg.ssh_nft, restore.as_bytes(), 0o644);
        let _ = reload();
        return ActionResult::err(format!(
            "Le pare-feu n'a pas pu être rechargé ({}) ; la configuration précédente a été restaurée.",
            out.failure_fr()
        ));
    }
    let mut r = ActionResult::ok(if enabled {
        format!("SSH n'est plus accessible que par le tunnel WireGuard ({WG_SERVER_ADDR}).")
    } else {
        "SSH est de nouveau accessible depuis Internet (par clés uniquement).".to_string()
    });
    r.data = Some(json!({"ssh_lockdown": enabled}));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::CmdOutput;
    use crate::testutil::{FakeRunner, fake_key, fake_pub};
    use std::os::unix::fs::PermissionsExt;

    fn setup() -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::under(dir.path());
        cfg.primary_ipv4 = || Some(Ipv4Addr::new(203, 0, 113, 7));
        (dir, cfg)
    }

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn add_device_creates_keys_registry_and_configs() {
        let (_d, cfg) = setup();
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = add_device(&ctx, "laptop");
        assert!(r.ok, "{r:?}");

        // Clé serveur créée (première clé), clé client = deuxième.
        let server_priv = fake_key(1);
        let client_priv = fake_key(2);
        assert_eq!(std::fs::read_to_string(cfg.server_key()).unwrap().trim(), server_priv);
        assert_eq!(mode(&cfg.server_key()), 0o600);
        assert_eq!(mode(&cfg.wireguard_dir), 0o700);
        assert_eq!(std::fs::read_to_string(cfg.server_pub()).unwrap().trim(), fake_pub(&server_priv));

        // Données visibles par le modèle : nom, IP, clé publique, rien d'autre.
        let data = r.data.clone().unwrap();
        assert_eq!(data, json!({"name": "laptop", "ip": "10.77.0.2", "public_key": fake_pub(&client_priv)}));
        let model = r.for_model().to_string();
        assert!(!model.contains(&client_priv) && !model.contains(&server_priv));

        // Configuration client réservée à l'utilisateur.
        let uo = r.user_only.clone().unwrap();
        assert_eq!(uo["filename"], "osmose-laptop.conf");
        let conf = uo["config"].as_str().unwrap();
        assert!(conf.contains(&format!("PrivateKey = {client_priv}")));
        assert!(conf.contains("Address = 10.77.0.2/32"));
        assert!(conf.contains(&format!("PublicKey = {}", fake_pub(&server_priv))));
        assert!(conf.contains("Endpoint = 203.0.113.7:51820"));
        assert!(conf.contains("AllowedIPs = 10.77.0.1/32"));
        assert!(conf.contains("PersistentKeepalive = 25"));
        assert!(uo["qr_utf8"].as_str().unwrap().contains('▀'));
        assert!(uo["qr_svg"].as_str().unwrap().contains("<svg"));

        // Le serveur ne garde pas la clé privée du client.
        let registry = std::fs::read_to_string(cfg.devices_file()).unwrap();
        let wg0 = std::fs::read_to_string(&cfg.wg_conf).unwrap();
        assert!(!registry.contains(&client_priv) && !wg0.contains(&client_priv));
        assert!(!registry.contains(&server_priv));
        assert_eq!(mode(&cfg.devices_file()), 0o600);
        assert_eq!(mode(&cfg.wg_conf), 0o600);
        assert!(wg0.contains(&format!("PrivateKey = {server_priv}")));
        assert!(wg0.contains(&format!("PublicKey = {}\nAllowedIPs = 10.77.0.2/32", fake_pub(&client_priv))));
        let reg = load_registry(&cfg).unwrap();
        assert_eq!(reg.devices.len(), 1);
        assert!(reg.devices[0].created_at.ends_with('Z'));

        // Interface présente (fausse commande réussie) → application à chaud.
        assert!(runner.ran("/usr/bin/wg show wg0 public-key"));
        assert!(runner.ran(&format!("/usr/bin/wg-quick strip {}", cfg.wg_conf.display())));
        assert!(runner.ran("/usr/bin/wg syncconf wg0 "));
        // Le fichier temporaire de syncconf est supprimé.
        let leftovers: Vec<_> = std::fs::read_dir(&cfg.wireguard_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with('.'))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        // La clé privée n'est passée que par stdin (wg pubkey), jamais en argument.
        for c in runner.calls.lock().unwrap().iter() {
            assert!(!c.args.iter().any(|a| a.contains(&client_priv) || a.contains(&server_priv)), "{c:?}");
        }
    }

    #[test]
    fn duplicate_names_ips_and_revocation() {
        let (_d, cfg) = setup();
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(add_device(&ctx, "laptop").ok);
        assert!(add_device(&ctx, "phone").ok);
        let dup = add_device(&ctx, "laptop");
        assert!(!dup.ok && dup.message.contains("existe déjà"));
        let reg = load_registry(&cfg).unwrap();
        assert_eq!(reg.devices.iter().map(|d| d.ip.to_string()).collect::<Vec<_>>(), ["10.77.0.2", "10.77.0.3"]);
        // La clé serveur n'est générée qu'une fois.
        assert_eq!(std::fs::read_to_string(cfg.server_key()).unwrap().trim(), fake_key(1));

        let r = revoke_device(&ctx, "laptop");
        assert!(r.ok, "{r:?}");
        assert!(!std::fs::read_to_string(&cfg.wg_conf).unwrap().contains("10.77.0.2/32"));
        assert!(!revoke_device(&ctx, "laptop").ok);
        // L'adresse libérée est réutilisée.
        let r = add_device(&ctx, "tablet");
        assert_eq!(r.data.unwrap()["ip"], "10.77.0.2");
    }

    #[test]
    fn interface_down_starts_the_unit() {
        let (_d, cfg) = setup();
        let runner = FakeRunner::new();
        runner.on("/usr/bin/wg show wg0", CmdOutput::fail(1, "Unable to access interface: No such device"));
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(add_device(&ctx, "laptop").ok);
        assert!(runner.ran("/usr/bin/systemctl enable --now wg-quick@wg0.service"));
        assert!(!runner.ran("/usr/bin/wg syncconf"));
    }

    #[test]
    fn endpoint_from_config_and_private_address_warning() {
        let (_d, mut cfg) = setup();
        let runner = FakeRunner::new();
        cfg.primary_ipv4 = || Some(Ipv4Addr::new(10, 0, 0, 5));
        {
            let ctx = Ctx { runner: &runner, cfg: &cfg };
            let r = add_device(&ctx, "a");
            assert!(r.message.contains("10.0.0.5 est privée"), "{}", r.message);
        }
        std::fs::create_dir_all(cfg.system_config.parent().unwrap()).unwrap();
        std::fs::write(&cfg.system_config, "[remote]\nendpoint = \"vps.example.org\"\n").unwrap();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = add_device(&ctx, "b");
        assert!(r.user_only.unwrap()["config"].as_str().unwrap().contains("Endpoint = vps.example.org:51820"));
        assert!(!r.message.contains("privée"));

        // Endpoint malveillant : refusé avant toute génération de clé.
        std::fs::write(&cfg.system_config, "[remote]\nendpoint = \"x\\n[Peer]\"\n").unwrap();
        let before = runner.count("/usr/bin/wg genkey");
        let r = add_device(&ctx, "c");
        assert!(!r.ok && r.message.contains("remote.endpoint invalide"));
        assert_eq!(runner.count("/usr/bin/wg genkey"), before);
    }

    #[test]
    fn endpoint_normalization() {
        assert_eq!(normalize_endpoint("203.0.113.5").unwrap(), "203.0.113.5:51820");
        assert_eq!(normalize_endpoint("203.0.113.5:4500").unwrap(), "203.0.113.5:4500");
        assert_eq!(normalize_endpoint("vps.example.org:51820").unwrap(), "vps.example.org:51820");
        assert_eq!(normalize_endpoint("2001:db8::1").unwrap(), "[2001:db8::1]:51820");
        assert_eq!(normalize_endpoint("[2001:db8::1]:443").unwrap(), "[2001:db8::1]:443");
        for bad in ["", "a b", "x:0", "x:99999", "[::1", "[zz]:1", "host\nPostUp = id", "-x.org", "a..b"] {
            assert!(normalize_endpoint(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn list_devices_reports_handshakes() {
        let (_d, cfg) = setup();
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(add_device(&ctx, "laptop").ok);
        assert!(add_device(&ctx, "phone").ok);
        let laptop_pub = fake_pub(&fake_key(2));
        let phone_pub = fake_pub(&fake_key(3));
        runner.on(
            "/usr/bin/wg show wg0 latest-handshakes",
            CmdOutput::ok(format!("{laptop_pub}\t1796310000\n{phone_pub}\t0\n")),
        );
        let r = list_devices(&ctx);
        assert!(r.ok);
        let data = r.data.unwrap();
        assert_eq!(data["devices"][0]["last_handshake"], "2026-12-03T15:00:00Z");
        assert!(data["devices"][1]["last_handshake"].is_null());
        assert_eq!(data["interface_up"], true);
        assert!(r.message.starts_with("2 appareils autorisés : laptop (10.77.0.2, dernière connexion 2026-12-03T15:00:00Z), phone (10.77.0.3, jamais connecté)"), "{}", r.message);
        assert!(!runner.ran("/usr/bin/wg show wg0 dump"));
    }

    #[test]
    fn lockdown_requires_a_working_device_and_rolls_back_on_failure() {
        let (_d, cfg) = setup();
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let r = lockdown(&ctx, true);
        assert!(!r.ok && r.message.contains("Aucun appareil"), "{}", r.message);
        assert!(!cfg.ssh_nft.exists());

        assert!(add_device(&ctx, "laptop").ok);
        let r = lockdown(&ctx, true);
        assert!(!r.ok && r.message.contains("encore connecté"), "{}", r.message);

        let laptop_pub = fake_pub(&fake_key(2));
        runner.on("/usr/bin/wg show wg0 latest-handshakes", CmdOutput::ok(format!("{laptop_pub}\t1796310000\n")));
        let r = lockdown(&ctx, true);
        assert!(r.ok, "{r:?}");
        assert_eq!(std::fs::read_to_string(&cfg.ssh_nft).unwrap(), SSH_NFT_LOCKED);
        assert_eq!(mode(&cfg.ssh_nft), 0o644);
        assert!(runner.ran(&format!("/usr/sbin/nft -f {}", cfg.nftables_conf.display())));
        assert!(lockdown_active(&cfg));

        // Dernier appareil : révocation refusée tant que le verrouillage est actif.
        let r = revoke_device(&ctx, "laptop");
        assert!(!r.ok && r.message.contains("dernier appareil"));

        // Échec de nft → restauration du fichier précédent.
        runner.on("/usr/sbin/nft", CmdOutput::fail(1, "Error: syntax error"));
        let r = lockdown(&ctx, false);
        assert!(!r.ok && r.message.contains("restaurée"), "{}", r.message);
        assert_eq!(std::fs::read_to_string(&cfg.ssh_nft).unwrap(), SSH_NFT_LOCKED);

        runner.on("/usr/sbin/nft", CmdOutput::ok(""));
        let r = lockdown(&ctx, false);
        assert!(r.ok);
        assert_eq!(std::fs::read_to_string(&cfg.ssh_nft).unwrap(), SSH_NFT_OPEN);
        assert!(!lockdown_active(&cfg));
        assert!(revoke_device(&ctx, "laptop").ok);
    }

    #[test]
    fn lockdown_refused_when_tunnel_is_down() {
        let (_d, cfg) = setup();
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(add_device(&ctx, "laptop").ok);
        runner.on("/usr/bin/wg show wg0", CmdOutput::fail(1, "No such device"));
        let r = lockdown(&ctx, true);
        assert!(!r.ok && r.message.contains("n'est pas actif"), "{}", r.message);
    }

    #[test]
    fn nft_fragments_follow_the_image_contract() {
        assert!(SSH_NFT_LOCKED.contains("table inet osmose_ssh {"));
        assert!(SSH_NFT_LOCKED.contains("type filter hook input priority -10; policy accept;"));
        assert!(SSH_NFT_LOCKED.contains(&format!("iifname != \"{WG_INTERFACE}\" tcp dport 22 drop")));
        assert!(SSH_NFT_OPEN.contains("table inet osmose_ssh {\n}\n"));
        assert!(!SSH_NFT_OPEN.contains("dport"));
    }

    #[test]
    fn corrupted_registry_is_reported() {
        let (_d, cfg) = setup();
        std::fs::create_dir_all(&cfg.wireguard_dir).unwrap();
        let k = fake_pub(&fake_key(9));
        std::fs::write(
            cfg.devices_file(),
            format!("[[device]]\nname = \"a\"\npublic_key = \"{k}\"\nip = \"10.77.0.1\"\ncreated_at = \"x\"\n"),
        )
        .unwrap();
        assert!(load_registry(&cfg).unwrap_err().contains("corrompu"));
        std::fs::write(cfg.devices_file(), format!("[[device]]\nname = \"a\"\npublic_key = \"{k}\"\nip = \"10.77.0.9\"\ncreated_at = \"x\"\n[[device]]\nname = \"a\"\npublic_key = \"{k}\"\nip = \"10.77.0.8\"\ncreated_at = \"x\"\n")).unwrap();
        assert!(load_registry(&cfg).is_err());
        assert!(is_valid_key(&fake_key(1)));
        assert!(!is_valid_key("short="));
    }
}
