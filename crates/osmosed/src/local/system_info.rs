//! Outil `system_info` : instantané de la machine (lecture seule).

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;

use osmose_proto::broker::ActionResult;
use serde::Serialize;
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Address {
    pub interface: String,
    pub address: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SystemInfo {
    pub os: String,
    pub arch: String,
    pub uptime_seconds: u64,
    pub load: [f64; 3],
    pub cpus: usize,
    pub memory_total_mib: u64,
    pub memory_available_mib: u64,
    pub swap_total_mib: u64,
    pub swap_free_mib: u64,
    pub disk_total_mib: u64,
    pub disk_available_mib: u64,
    pub addresses: Vec<Address>,
    pub wine_installed: bool,
}

/// `/proc/meminfo` → valeurs en Kio.
pub fn parse_meminfo(s: &str) -> HashMap<String, u64> {
    s.lines()
        .filter_map(|l| {
            let (k, rest) = l.split_once(':')?;
            let v = rest.split_whitespace().next()?.parse().ok()?;
            Some((k.trim().to_string(), v))
        })
        .collect()
}

/// `PRETTY_NAME` de `/etc/os-release` (guillemets retirés).
pub fn parse_os_release(s: &str) -> Option<String> {
    s.lines().find_map(|l| {
        let v = l.strip_prefix("PRETTY_NAME=")?;
        let v = v.trim().trim_matches('"').trim_matches('\'');
        (!v.is_empty()).then(|| v.chars().take(100).collect())
    })
}

pub fn parse_loadavg(s: &str) -> [f64; 3] {
    let mut it = s.split_whitespace().map(|x| x.parse::<f64>().unwrap_or(0.0));
    [it.next().unwrap_or(0.0), it.next().unwrap_or(0.0), it.next().unwrap_or(0.0)]
}

pub fn parse_uptime(s: &str) -> u64 {
    s.split_whitespace().next().and_then(|x| x.parse::<f64>().ok()).map(|f| f as u64).unwrap_or(0)
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn disk(path: &str) -> (u64, u64) {
    match nix::sys::statvfs::statvfs(path) {
        Ok(st) => {
            // amd64 et arm64 : `c_ulong` et `fsblkcnt_t` sont des u64.
            let frag = st.fragment_size();
            let frag = if frag == 0 { st.block_size() } else { frag };
            (st.blocks() * frag / (1024 * 1024), st.blocks_available() * frag / (1024 * 1024))
        }
        Err(_) => (0, 0),
    }
}

fn addresses() -> Vec<Address> {
    let mut out = Vec::new();
    let Ok(ifs) = nix::ifaddrs::getifaddrs() else { return out };
    for i in ifs {
        if i.flags.contains(nix::net::if_::InterfaceFlags::IFF_LOOPBACK) {
            continue;
        }
        let Some(addr) = i.address else { continue };
        let ip: IpAddr = if let Some(v4) = addr.as_sockaddr_in() {
            IpAddr::V4(v4.ip())
        } else if let Some(v6) = addr.as_sockaddr_in6() {
            let ip = v6.ip();
            // Adresses de lien local (fe80::/10) : sans intérêt.
            if ip.segments()[0] & 0xffc0 == 0xfe80 {
                continue;
            }
            IpAddr::V6(ip)
        } else {
            continue;
        };
        out.push(Address { interface: i.interface_name.chars().take(32).collect(), address: ip.to_string() });
        if out.len() >= 16 {
            break;
        }
    }
    out
}

/// Wine est-il installé (paquets Debian ou Hangover) ?
pub fn wine_installed() -> bool {
    ["/usr/bin/wine", "/usr/bin/wine64", "/usr/lib/wine/wine64", "/usr/lib/wine/wine"]
        .iter()
        .any(|p| Path::new(p).exists())
}

pub fn collect() -> SystemInfo {
    let mem = parse_meminfo(&read("/proc/meminfo"));
    let mib = |k: &str| mem.get(k).copied().unwrap_or(0) / 1024;
    let (disk_total, disk_avail) = disk("/");
    SystemInfo {
        os: parse_os_release(&read("/etc/os-release")).unwrap_or_else(|| "Linux".into()),
        arch: std::env::consts::ARCH.to_string(),
        uptime_seconds: parse_uptime(&read("/proc/uptime")),
        load: parse_loadavg(&read("/proc/loadavg")),
        cpus: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
        memory_total_mib: mib("MemTotal"),
        memory_available_mib: mib("MemAvailable"),
        swap_total_mib: mib("SwapTotal"),
        swap_free_mib: mib("SwapFree"),
        disk_total_mib: disk_total,
        disk_available_mib: disk_avail,
        addresses: addresses(),
        wine_installed: wine_installed(),
    }
}

/// Taille lisible en français (« 512 Mo », « 1,5 Go »).
pub fn fmt_mib(mib: u64) -> String {
    if mib < 1024 {
        format!("{mib} Mo")
    } else {
        let g = mib as f64 / 1024.0;
        if g >= 100.0 { format!("{g:.0} Go") } else { format!("{g:.1} Go").replace('.', ",") }
    }
}

/// Durée lisible en français (« 2 j 3 h », « 5 h 12 min », « 7 min »).
pub fn fmt_duration(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, (secs % 86400) / 3600, (secs % 3600) / 60);
    if d > 0 {
        format!("{d} j {h} h")
    } else if h > 0 {
        format!("{h} h {m} min")
    } else {
        format!("{m} min")
    }
}

/// Résumé français d'un instantané.
pub fn summary_fr(i: &SystemInfo) -> String {
    format!(
        "{} ({}), allumé depuis {} ; mémoire disponible {} sur {} ; disque libre {} sur {} ; charge {:.2} ({} processeur{}) ; Wine {}.",
        i.os,
        i.arch,
        fmt_duration(i.uptime_seconds),
        fmt_mib(i.memory_available_mib),
        fmt_mib(i.memory_total_mib),
        fmt_mib(i.disk_available_mib),
        fmt_mib(i.disk_total_mib),
        i.load[0],
        i.cpus,
        if i.cpus > 1 { "s" } else { "" },
        if i.wine_installed { "installé" } else { "non installé" },
    )
}

pub fn action() -> ActionResult {
    let info = collect();
    let mut r = ActionResult::ok(summary_fr(&info));
    r.data = Some(serde_json::to_value(&info).unwrap_or_else(|_| json!({})));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsers() {
        let m = parse_meminfo(
            "MemTotal:        2014340 kB\nMemAvailable:    1500000 kB\nHugePages_Total:       0\nbad line\n",
        );
        assert_eq!(m["MemTotal"], 2014340);
        assert_eq!(m["MemAvailable"], 1500000);
        assert_eq!(m["HugePages_Total"], 0);
        assert_eq!(
            parse_os_release("NAME=\"Debian GNU/Linux\"\nPRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\n").as_deref(),
            Some("Debian GNU/Linux 13 (trixie)")
        );
        assert_eq!(parse_os_release("ID=debian\n"), None);
        assert_eq!(parse_loadavg("0.52 0.40 0.31 1/123 4567\n"), [0.52, 0.40, 0.31]);
        assert_eq!(parse_loadavg(""), [0.0; 3]);
        assert_eq!(parse_uptime("12345.67 2345.00\n"), 12345);
    }

    #[test]
    fn french_formatting() {
        assert_eq!(fmt_mib(512), "512 Mo");
        assert_eq!(fmt_mib(1536), "1,5 Go");
        assert_eq!(fmt_mib(200 * 1024), "200 Go");
        assert_eq!(fmt_duration(7 * 60), "7 min");
        assert_eq!(fmt_duration(3 * 3600 + 120), "3 h 2 min");
        assert_eq!(fmt_duration(2 * 86400 + 3 * 3600), "2 j 3 h");
    }

    #[test]
    fn live_snapshot_is_sane() {
        let i = collect();
        assert!(i.memory_total_mib > 0);
        assert!(i.disk_total_mib > 0);
        assert!(i.cpus >= 1);
        let r = action();
        assert!(r.ok);
        assert!(r.user_only.is_none());
        assert!(r.data.unwrap()["memory_total_mib"].as_u64().unwrap() > 0);
    }
}
