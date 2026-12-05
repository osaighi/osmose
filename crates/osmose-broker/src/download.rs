//! Téléchargement des paquets Wine épinglés (HTTPS + SHA-256) avec l'outil d'apt.
//!
//! `apt-helper download-file <url> <fichier> SHA256:<empreinte>` (paquet `apt`, toujours
//! présent) télécharge avec la pile TLS et la configuration de proxy d'apt, refuse toute
//! redirection HTTPS → HTTP et rejette le fichier si l'empreinte diffère. Il est lancé :
//! - par l'exécuteur de commandes (sans shell, environnement vidé, délai maximal) ;
//! - sous `prlimit --fsize=<max>` : un serveur hostile ne peut pas remplir le disque
//!   (au-delà de la limite, le noyau tue le téléchargement par SIGXFSZ) ;
//! - avec `APT::Sandbox::User=root` : le répertoire de destination est réservé à root
//!   (0700), l'utilisateur `_apt` ne pourrait pas y écrire.
//!
//! Le broker revérifie ensuite lui-même l'empreinte du fichier obtenu.
//!
//! Avant ce module, le broker embarquait reqwest + rustls + aws-lc : environ 2,8 Mo de plus
//! dans un binaire root, pour un chemin facultatif (arm64).

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::actions::Ctx;
use crate::runner::{Cmd, bin};

/// Délai maximal d'un téléchargement.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45 * 60);
/// Longueur maximale d'une URL acceptée.
const MAX_URL_LEN: usize = 2048;

/// Hexadécimal minuscule.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// SHA-256 hexadécimal d'un contenu.
pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// SHA-256 hexadécimal d'un fichier, lu par morceaux (jamais entièrement en mémoire).
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// Caractères autorisés dans le chemin / la requête d'une URL (RFC 3986, sans espace,
/// guillemet, barre oblique inverse, accolade, chevron ni caractère non ASCII).
fn url_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:@/?#%".contains(c)
}

/// Vérifie qu'une URL est en HTTPS, sans identifiants, avec un hôte DNS ou IPv4 simple.
/// Volontairement plus stricte que la RFC : elle est donnée telle quelle à apt-helper.
pub fn check_https_url(url: &str) -> Result<(), String> {
    let refuse = || format!("URL refusée : « {url} »");
    if url.len() > MAX_URL_LEN || !url.is_ascii() || url.chars().any(|c| c.is_ascii_control()) {
        return Err(refuse());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(format!("URL refusée (HTTPS obligatoire) : « {url} »"));
    };
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(split);
    if !path.chars().all(url_path_char) {
        return Err(refuse());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    let port_ok = port.is_none_or(|p| {
        !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n > 0)
    });
    if host_ok && port_ok { Ok(()) } else { Err(refuse()) }
}

/// Commande de téléchargement (sans shell) : `prlimit --fsize=<max> -- apt-helper …`.
pub fn download_cmd(url: &str, dest: &Path, sha256: &str, max_bytes: u64) -> Cmd {
    Cmd::new(
        bin::PRLIMIT,
        [
            format!("--fsize={max_bytes}"),
            "--".into(),
            bin::APT_HELPER.into(),
            "-o".into(),
            "APT::Sandbox::User=root".into(),
            "download-file".into(),
            url.into(),
            dest.to_string_lossy().into_owned(),
            format!("SHA256:{sha256}"),
        ],
    )
    .timeout(DOWNLOAD_TIMEOUT)
}

/// Télécharge `url` dans `dest` (répertoire réservé à root) et vérifie son SHA-256
/// (`sha256` : 64 caractères hexadécimaux minuscules). Erreur en français.
pub fn download(ctx: &Ctx<'_>, url: &str, dest: &Path, sha256: &str, max_bytes: u64) -> Result<(), String> {
    check_https_url(url)?;
    if sha256.len() != 64 || !sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!("Empreinte SHA-256 invalide pour {url}."));
    }
    let out = ctx.run(&download_cmd(url, dest, sha256, max_bytes));
    if !out.success() {
        let all = format!("{}\n{}", out.stderr, out.stdout);
        return Err(if out.timed_out {
            format!("Téléchargement de {url} trop long : interrompu.")
        } else if all.contains("Hash Sum mismatch") {
            format!("Empreinte SHA-256 incorrecte pour {url} : le fichier a été rejeté (attendu {sha256}).")
        } else if out.status.is_none() || all.contains("received signal 25.") {
            // SIGXFSZ (25) : la limite de prlimit a tué apt-helper ou sa méthode https
            // (« E: Sub-process https received signal 25. », vérifié avec apt 3.0.4).
            format!(
                "Téléchargement de {url} interrompu : fichier trop volumineux (plus de {} Mo) ou transfert coupé.",
                max_bytes / (1024 * 1024)
            )
        } else {
            format!("Téléchargement de {url} impossible ({}).", out.failure_fr())
        });
    }
    // Seconde vérification, indépendante d'apt.
    let got = sha256_file(dest).map_err(|e| format!("Fichier téléchargé illisible ({url}) : {e}."))?;
    if got != sha256 {
        let _ = std::fs::remove_file(dest);
        return Err(format!(
            "Empreinte SHA-256 incorrecte pour {url} : le fichier a été rejeté (attendu {sha256}, obtenu {got})."
        ));
    }
    let size = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(u64::MAX);
    if size > max_bytes {
        let _ = std::fs::remove_file(dest);
        return Err(format!("Fichier trop volumineux : {url}."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::runner::CmdOutput;
    use crate::testutil::FakeRunner;

    #[test]
    fn sha256_of_known_input_and_file() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&p, &data).unwrap();
        assert_eq!(sha256_file(&p).unwrap(), sha256_hex(&data));
    }

    #[test]
    fn only_plain_https_urls_are_accepted() {
        for ok in [
            "https://deb.example.org/a.deb",
            "https://deb.example.org:8443/pool/h/hangover-wine_10.0~rc1+x_arm64.deb",
            "https://github.com/o/r/releases/download/v10.5/x.tar?id=2&a=%20",
            "https://203.0.113.4/a.deb",
        ] {
            assert!(check_https_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://deb.example.org/a.deb",
            "file:///etc/shadow",
            "ftp://x/y",
            "https://user:pw@x/y",
            "https://x@y/z",
            "https:///a.deb",
            "https://-x.org/a",
            "https://x..org/a",
            "https://x.org:0/a",
            "https://x.org:99999/a",
            "https://x.org:/a",
            "https://[::1]/a",
            "https://x.org/a b",
            "https://x.org/a\nb",
            "https://x.org/a\\b",
            "https://x.org/é",
            "-o/x",
            "nonsense",
        ] {
            assert!(check_https_url(bad).is_err(), "{bad}");
        }
    }

    fn with_payload(runner: &FakeRunner, payload: &'static [u8]) {
        runner.hook(move |cmd| {
            if cmd.program != bin::PRLIMIT {
                return None;
            }
            let dest = &cmd.args[cmd.args.len() - 2];
            std::fs::write(dest, payload).unwrap();
            Some(CmdOutput::ok("Get:1 x\n"))
        });
    }

    #[test]
    fn download_runs_apt_helper_under_a_file_size_limit_and_rechecks_the_hash() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::under(dir.path());
        let runner = FakeRunner::new();
        with_payload(&runner, b"deb");
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let dest = dir.path().join("01-a.deb");
        let sha = sha256_hex(b"deb");
        download(&ctx, "https://x.org/a.deb", &dest, &sha, 1000).unwrap();
        let calls = runner.calls.lock().unwrap().clone();
        assert_eq!(calls[0].program, "/usr/bin/prlimit");
        assert_eq!(
            calls[0].args,
            [
                "--fsize=1000",
                "--",
                "/usr/lib/apt/apt-helper",
                "-o",
                "APT::Sandbox::User=root",
                "download-file",
                "https://x.org/a.deb",
                dest.to_str().unwrap(),
                &format!("SHA256:{sha}"),
            ]
        );

        // apt-helper « réussit » mais le contenu ne correspond pas : rejeté et supprimé.
        let runner = FakeRunner::new();
        with_payload(&runner, b"tampered");
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        let dest = dir.path().join("02-a.deb");
        let e = download(&ctx, "https://x.org/a.deb", &dest, &sha, 1000).unwrap_err();
        assert!(e.contains("SHA-256 incorrecte"), "{e}");
        assert!(!dest.exists());
    }

    #[test]
    fn download_failures_are_explained_in_french() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::under(dir.path());
        let dest = dir.path().join("a.deb");
        let sha = "0".repeat(64);
        let cases = [
            (
                CmdOutput::fail(100, "E: Failed to fetch https://x.org/a.deb  Hash Sum mismatch\nE: Download Failed\n"),
                "SHA-256 incorrecte",
            ),
            (
                CmdOutput { status: None, stderr: "File size limit exceeded\n".into(), ..Default::default() },
                "trop volumineux (plus de 0 Mo)",
            ),
            (
                CmdOutput::fail(
                    100,
                    "E: Method https has died unexpectedly!\nE: Sub-process https received signal 25.\nE: Download Failed\n",
                ),
                "trop volumineux (plus de 0 Mo)",
            ),
            (CmdOutput { status: None, timed_out: true, ..Default::default() }, "trop long"),
            (
                CmdOutput::fail(100, "E: Failed to fetch https://x.org/a.deb  404  Not Found\nE: Download Failed\n"),
                "impossible (code 100 : E: Failed to fetch",
            ),
        ];
        for (out, expected) in cases {
            let runner = FakeRunner::new();
            runner.on("/usr/bin/prlimit", out);
            let ctx = Ctx { runner: &runner, cfg: &cfg };
            let e = download(&ctx, "https://x.org/a.deb", &dest, &sha, 1000).unwrap_err();
            assert!(e.contains(expected), "{e}");
        }
        // Rien n'est lancé pour une URL ou une empreinte invalide.
        let runner = FakeRunner::new();
        let ctx = Ctx { runner: &runner, cfg: &cfg };
        assert!(download(&ctx, "http://x.org/a.deb", &dest, &sha, 1).is_err());
        assert!(download(&ctx, "https://x.org/a.deb", &dest, "ABC", 1).is_err());
        assert!(runner.lines().is_empty());
    }
}
