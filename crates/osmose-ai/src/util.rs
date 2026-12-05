//! Petits utilitaires partagés par les fournisseurs (temps, masquage, client HTTP).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Secondes Unix courantes.
pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Horodatage UTC RFC 3339 à la seconde (`2026-12-03T15:16:00Z`).
pub fn rfc3339_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60)
}

/// Analyse un horodatage RFC 3339 (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`) en secondes Unix.
pub fn parse_rfc3339(s: &str) -> Option<u64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let part = s.get(r)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let (y, mo, d, h, mi, se) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        let n = frac.bytes().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 {
            return None;
        }
        rest = &frac[n..];
    }
    let offset: i64 = match rest {
        "Z" | "z" => 0,
        _ => {
            let rb = rest.as_bytes();
            if rb.len() != 6 || rb[3] != b':' || !matches!(rb[0], b'+' | b'-') {
                return None;
            }
            let oh: i64 = rest.get(1..3)?.parse().ok()?;
            let om: i64 = rest.get(4..6)?.parse().ok()?;
            let o = oh * 3600 + om * 60;
            if rb[0] == b'-' { -o } else { o }
        }
    };
    let days = days_from_civil(y, mo as u32, d as u32);
    let t = days * 86_400 + h * 3600 + mi * 60 + se - offset;
    u64::try_from(t).ok()
}

// Algorithmes de H. Hinnant (calendrier grégorien proleptique).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Masque une adresse e-mail pour l'affichage : `camille@example.com` → `c***@example.com`.
pub fn mask_email(email: &str) -> String {
    let email = email.trim();
    match email.rsplit_once('@') {
        Some((local, domain)) if !domain.is_empty() => match local.chars().next() {
            Some(c) => format!("{c}***@{domain}"),
            None => format!("***@{domain}"),
        },
        _ => "***".to_string(),
    }
}

/// Comparaison en temps constant (valeurs `state`, `nonce`).
pub fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Tronque à `max` caractères (sans couper un caractère UTF-8) et retire les caractères de contrôle.
pub fn clean_text(s: &str, max: usize) -> String {
    let mut out: String = s.chars().filter(|c| !c.is_control() || *c == '\n').take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

/// Code d'erreur « machine » assaini (lettres, chiffres, `_ . -`), pour l'inclure dans un message.
pub fn clean_code(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')).take(80).collect()
}

/// Identifiant opaque raisonnable (client_id, call_id…) : ASCII imprimable sans espace, borné.
pub fn is_sane_id(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':'))
}

/// Client HTTP commun : délais bornés, pas de redirection (aucun secret ne doit suivre une redirection).
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("osmose/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_default()
}

/// Lit un corps de réponse en le bornant (messages d'erreur).
pub async fn read_body_limited(resp: reqwest::Response, limit: usize) -> String {
    use futures::StreamExt;
    let mut out = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        let room = limit.saturating_sub(out.len());
        out.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if out.len() >= limit {
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Envoie une requête en la réessayant (3 tentatives, attente 1 s puis 2 s) sur erreur de connexion
/// ou statut temporaire (500, 502, 503, 504, 529). Jamais sur 429 (limite d'usage : pause).
/// La dernière réponse est renvoyée telle quelle : l'appelant interprète le statut.
pub async fn send_with_retry(make: impl Fn() -> reqwest::RequestBuilder) -> Result<reqwest::Response, crate::AiError> {
    const ATTEMPTS: u32 = 3;
    let mut attempt = 0;
    loop {
        attempt += 1;
        match make().send().await {
            Ok(resp) => {
                let s = resp.status().as_u16();
                if attempt < ATTEMPTS && matches!(s, 500 | 502 | 503 | 504 | 529) {
                    tokio::time::sleep(Duration::from_secs(u64::from(attempt))).await;
                    continue;
                }
                return Ok(resp);
            }
            Err(e) if attempt < ATTEMPTS && (e.is_connect() || e.is_timeout()) => {
                tokio::time::sleep(Duration::from_secs(u64::from(attempt))).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Cherche un exécutable : d'abord dans `path_env` (format `PATH`), puis dans `extra`.
pub fn find_executable(
    name: &str,
    path_env: Option<&std::ffi::OsStr>,
    extra: &[std::path::PathBuf],
) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let is_exec = |p: &std::path::Path| {
        std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    };
    if let Some(path) = path_env {
        for dir in std::env::split_paths(path) {
            if dir.is_absolute() {
                let cand = dir.join(name);
                if is_exec(&cand) {
                    return Some(cand);
                }
            }
        }
    }
    extra.iter().find(|p| is_exec(p)).cloned()
}

/// Le répertoire personnel de l'utilisateur.
pub fn home_dir() -> std::path::PathBuf {
    std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from("/root"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_roundtrip() {
        for t in [0u64, 951_782_400, 1_790_032_532, 4_102_444_800] {
            assert_eq!(parse_rfc3339(&rfc3339_utc(t)), Some(t), "{}", rfc3339_utc(t));
        }
        assert_eq!(rfc3339_utc(1_790_032_532), "2026-09-21T23:15:32Z");
        assert_eq!(parse_rfc3339("2026-09-21T23:15:32.123456Z"), Some(1_790_032_532));
        assert_eq!(parse_rfc3339("2026-09-22T01:15:32+02:00"), Some(1_790_032_532));
        assert_eq!(parse_rfc3339("2026-09-21T22:15:32-01:00"), Some(1_790_032_532));
        assert_eq!(parse_rfc3339("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("hier"), None);
        assert_eq!(parse_rfc3339("2026-09-21T23:15:32"), None);
    }

    #[test]
    fn masking_and_compare() {
        assert_eq!(mask_email("camille@example.com"), "c***@example.com");
        assert_eq!(mask_email("@example.com"), "***@example.com");
        assert_eq!(mask_email("pas-une-adresse"), "***");
        assert!(ct_eq("abc", "abc"));
        assert!(!ct_eq("abc", "abd"));
        assert!(!ct_eq("abc", "abcd"));
        assert_eq!(clean_code("subscription_sharing_x\n<script>"), "subscription_sharing_xscript");
        assert!(is_sane_id("oaiapp_123-abc", 200));
        assert!(!is_sane_id("a b", 200));
        assert!(!is_sane_id("", 200));
        assert_eq!(clean_text("é\u{7}tape", 3), "éta…");
    }
}
