//! Installation des programmes officiels d'Anthropic : `claude` (abonnement Claude, script
//! d'installation officiel exécuté tel quel) et `ant` (compte Claude Console, archive publiée
//! sur GitHub, somme SHA-256 vérifiée). Aucune commande n'est interprétée par un shell.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::term::{self, sanitize};
use crate::{Fail, Res};

pub const CURL: &str = "/usr/bin/curl";
pub const BASH: &str = "/usr/bin/bash";
pub const TAR: &str = "/usr/bin/tar";

pub const CLAUDE_INSTALL_URL: &str = "https://claude.ai/install.sh";
pub const CLAUDE_LEGAL_URL: &str = "https://code.claude.com/docs/en/legal-and-compliance";
pub const ANT_RELEASES: &str = "https://github.com/anthropics/anthropic-cli/releases";

const MAX_SCRIPT: u64 = 1024 * 1024;
const MAX_ARCHIVE: u64 = 200 * 1024 * 1024;

pub fn claude_conditions_fr() -> String {
    format!(
        "Installation du programme officiel « claude » d'Anthropic (Claude Code)\n\n\
         Conditions :\n\
         \x20 - Osmose lance le script d'installation officiel d'Anthropic ({CLAUDE_INSTALL_URL}) tel quel : \
         le programme n'est pas modifié.\n\
         \x20 - Vous vous connectez vous-même avec votre propre compte Claude (abonnement Pro ou Max) ; aucune \
         méthode d'authentification n'est retirée ni contournée.\n\
         \x20 - Osmose ne voit, ne stocke ni ne transmet jamais vos identifiants Claude et n'agit pas comme \
         intermédiaire : votre utilisation est facturée directement par Anthropic, selon votre abonnement.\n\
         \x20 - L'utilisation est soumise aux conditions d'Anthropic : {CLAUDE_LEGAL_URL}\n\n\
         Le programme sera installé pour votre compte uniquement (~/.local/bin/claude)."
    )
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| PathBuf::from("/"))
}

/// Lance `program args` (sans shell), avec un délai maximal ; renvoie la sortie standard.
async fn capture(program: &str, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
    let child = tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("{program} : {e}"))?;
    let out = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| format!("{program} : délai dépassé"))?
        .map_err(|e| format!("{program} : {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let msg = String::from_utf8_lossy(&out.stderr);
        let first = msg.lines().find(|l| !l.trim().is_empty()).unwrap_or("échec");
        Err(sanitize(&format!("{program} : {}", first.chars().take(300).collect::<String>())))
    }
}

/// Télécharge `url` (HTTPS uniquement, redirections comprises) dans `dest`.
async fn download(url: &str, dest: &Path) -> Result<(), String> {
    let dest = dest.to_str().ok_or("chemin de téléchargement invalide")?;
    capture(
        CURL,
        &[
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "-fsSL",
            "--max-time",
            "600",
            "-o",
            dest,
            "--",
            url,
        ],
        Duration::from_secs(620),
    )
    .await
    .map(drop)
}

fn private_tempdir() -> Res<tempfile::TempDir> {
    // Dossier 0700 propre à cette exécution.
    tempfile::Builder::new()
        .prefix("osm-install-")
        .tempdir()
        .map_err(|e| Fail::Msg(format!("dossier temporaire impossible à créer : {e}")))
}

// ---------------------------------------------------------------- claude

pub async fn claude_install() -> Res {
    println!("{}\n", claude_conditions_fr());
    if nix::unistd::geteuid().is_root() {
        println!(
            "Attention : vous êtes root. Le programme sera installé pour root seulement ; lancez plutôt cette \
             commande avec votre compte utilisateur.\n"
        );
    }
    if !term::confirm("Accepter ces conditions et installer le programme « claude » ?").await {
        return Err(Fail::Cancelled);
    }
    let dir = private_tempdir()?;
    let script = dir.path().join("install.sh");
    println!("Téléchargement du script officiel…");
    download(CLAUDE_INSTALL_URL, &script).await.map_err(Fail::Msg)?;
    let meta = std::fs::metadata(&script).map_err(|e| Fail::Msg(e.to_string()))?;
    let head = std::fs::read(&script).map_err(|e| Fail::Msg(e.to_string()))?;
    if meta.len() > MAX_SCRIPT || !head.starts_with(b"#!") {
        return Err(Fail::Msg("le script téléchargé n'a pas la forme attendue ; installation annulée.".into()));
    }
    // Équivalent de « curl -fsSL https://claude.ai/install.sh | bash », sans exécution partielle
    // d'un téléchargement interrompu, et avec le terminal attaché.
    let status = tokio::process::Command::new(BASH)
        .arg(&script)
        .current_dir(home())
        .status()
        .await
        .map_err(|e| Fail::Msg(format!("{BASH} : {e}")))?;
    drop(dir);
    if !status.success() {
        return Err(Fail::Msg("l'installation a échoué (voir les messages ci-dessus).".into()));
    }
    match osmose_ai::claude_code::ClaudeCode::new(crate::assistant::ai_settings()).locate() {
        Some(p) => println!("Programme « claude » installé : {}", p.display()),
        None => println!("Installation terminée, mais le programme « claude » n'a pas été trouvé dans ~/.local/bin."),
    }
    println!("Pour lier votre abonnement Claude : osm login claude");
    Ok(())
}

// ---------------------------------------------------------------- ant

/// Architecture des archives `ant` pour l'architecture Rust courante.
pub fn ant_arch(rust_arch: &str) -> Option<&'static str> {
    match rust_arch {
        "x86_64" => Some("amd64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

/// Version `X.Y.Z` (chiffres uniquement).
pub fn valid_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Version d'après l'adresse de redirection de `…/releases/latest` (`…/releases/tag/vX.Y.Z`).
pub fn version_from_release_url(url: &str) -> Option<String> {
    let (_, tag) = url.trim().rsplit_once("/releases/tag/")?;
    let v = tag.strip_prefix('v').unwrap_or(tag);
    valid_version(v).then(|| v.to_string())
}

pub fn archive_name(version: &str, arch: &str) -> String {
    format!("ant_{version}_linux_{arch}.tar.gz")
}

pub fn checksums_name(version: &str) -> String {
    format!("ant_{version}_checksums.txt")
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
        let pair = std::str::from_utf8(chunk).ok()?;
        out[i] = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

/// Somme SHA-256 de `file` dans une liste au format `sha256sum` (`<hex>  <nom>` ou `<hex> *<nom>`).
pub fn checksum_for(list: &str, file: &str) -> Option<[u8; 32]> {
    list.lines().find_map(|l| {
        let (hash, name) = l.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name);
        (name == file).then(|| hex32(hash)).flatten()
    })
}

/// Entrée du programme `ant` dans la liste d'une archive (`tar -t`), à la racine uniquement.
pub fn binary_entry(listing: &str) -> Option<String> {
    listing.lines().map(str::trim).find(|e| *e == "ant" || *e == "./ant").map(str::to_string)
}

pub fn ant_destination(root: bool, home: &Path) -> PathBuf {
    if root { PathBuf::from("/usr/local/bin/ant") } else { home.join(".local/bin/ant") }
}

async fn latest_ant_version() -> Result<String, String> {
    let out = capture(
        CURL,
        &[
            "--proto",
            "=https",
            "--tlsv1.2",
            "-fsS",
            "--max-time",
            "30",
            "-o",
            "/dev/null",
            "-w",
            "%{redirect_url}",
            "--",
            &format!("{ANT_RELEASES}/latest"),
        ],
        Duration::from_secs(40),
    )
    .await?;
    version_from_release_url(&String::from_utf8_lossy(&out))
        .ok_or_else(|| "dernière version introuvable ; indiquez-la avec --release X.Y.Z".to_string())
}

pub async fn ant_install(release: Option<String>) -> Res {
    let arch = ant_arch(std::env::consts::ARCH)
        .ok_or_else(|| Fail::Msg(format!("architecture non prise en charge : {}", std::env::consts::ARCH)))?;
    let version = match release {
        Some(v) => {
            let v = v.strip_prefix('v').unwrap_or(&v).to_string();
            if !valid_version(&v) {
                return Err(Fail::Msg("version invalide (format attendu : X.Y.Z).".into()));
            }
            v
        }
        None => {
            println!("Recherche de la dernière version de « ant »…");
            latest_ant_version().await.map_err(Fail::Msg)?
        }
    };
    let root = nix::unistd::geteuid().is_root();
    let dest = ant_destination(root, &home());
    println!(
        "\nInstallation de l'outil officiel « ant » d'Anthropic (compte Claude Console)\n\
         \x20 - Source : version {version} publiée sur {ANT_RELEASES} (licence Apache-2.0) ; la somme SHA-256 de \
         l'archive est vérifiée avant installation.\n\
         \x20 - Vous vous connectez vous-même à votre compte Claude Console ; l'utilisation de l'API est facturée \
         à l'usage par Anthropic, sur ce compte.\n\
         \x20 - « ant » conserve vos identifiants ; Osmose lui demande un jeton d'accès temporaire quand il en a \
         besoin et ne l'enregistre jamais sur le disque.\n\
         Destination : {}\n",
        dest.display()
    );
    if !term::confirm("Installer « ant » ?").await {
        return Err(Fail::Cancelled);
    }
    let dir = private_tempdir()?;
    let archive = archive_name(&version, arch);
    let sums = checksums_name(&version);
    let base = format!("{ANT_RELEASES}/download/v{version}");
    println!("Téléchargement de {archive}…");
    download(&format!("{base}/{sums}"), &dir.path().join(&sums)).await.map_err(Fail::Msg)?;
    download(&format!("{base}/{archive}"), &dir.path().join(&archive)).await.map_err(Fail::Msg)?;

    let list = osmosed::config::read_small(&dir.path().join(&sums)).map_err(|e| Fail::Msg(e.to_string()))?;
    let expected = checksum_for(&list, &archive)
        .ok_or_else(|| Fail::Msg(format!("{archive} absent de la liste des sommes de contrôle.")))?;
    let archive_path = dir.path().join(&archive);
    let size = std::fs::metadata(&archive_path).map_err(|e| Fail::Msg(e.to_string()))?.len();
    if size > MAX_ARCHIVE {
        return Err(Fail::Msg("archive trop volumineuse.".into()));
    }
    let bytes = std::fs::read(&archive_path).map_err(|e| Fail::Msg(e.to_string()))?;
    let actual: [u8; 32] = Sha256::digest(&bytes).into();
    drop(bytes);
    if actual != expected {
        return Err(Fail::Msg("la somme SHA-256 de l'archive ne correspond pas ; installation annulée.".into()));
    }

    let archive_arg = archive_path.to_str().ok_or_else(|| Fail::Msg("chemin invalide".into()))?;
    let listing = capture(TAR, &["-tzf", archive_arg], Duration::from_secs(60)).await.map_err(Fail::Msg)?;
    let entry = binary_entry(&String::from_utf8_lossy(&listing))
        .ok_or_else(|| Fail::Msg("programme « ant » absent de l'archive.".into()))?;
    let out_dir = dir.path().join("x");
    std::fs::create_dir(&out_dir).map_err(|e| Fail::Msg(e.to_string()))?;
    let out_arg = out_dir.to_str().ok_or_else(|| Fail::Msg("chemin invalide".into()))?;
    capture(
        TAR,
        &["-xzf", archive_arg, "-C", out_arg, "--no-same-owner", "--no-same-permissions", "--", &entry],
        Duration::from_secs(120),
    )
    .await
    .map_err(Fail::Msg)?;
    let extracted = out_dir.join("ant");
    let meta = std::fs::symlink_metadata(&extracted).map_err(|e| Fail::Msg(e.to_string()))?;
    if !meta.file_type().is_file() || meta.len() > MAX_ARCHIVE {
        return Err(Fail::Msg("programme « ant » invalide dans l'archive.".into()));
    }
    let program = std::fs::read(&extracted).map_err(|e| Fail::Msg(e.to_string()))?;
    if !program.starts_with(b"\x7fELF") {
        return Err(Fail::Msg("programme « ant » invalide dans l'archive.".into()));
    }
    osmosed::config::write_atomic(&dest, &program, 0o755)
        .map_err(|e| Fail::Msg(format!("{} : {e}", dest.display())))?;
    drop(dir);

    let dest_str = dest.to_string_lossy().into_owned();
    match capture(&dest_str, &["--version"], Duration::from_secs(10)).await {
        Ok(v) => println!(
            "« ant » installé : {} ({})",
            dest.display(),
            sanitize(String::from_utf8_lossy(&v).lines().next().unwrap_or("").trim())
        ),
        Err(_) => println!("« ant » installé : {}", dest.display()),
    }
    println!("Pour lier votre compte Claude Console : osm login claude-console");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_cover_the_requirements() {
        let c = claude_conditions_fr();
        assert!(c.contains(CLAUDE_INSTALL_URL));
        assert!(c.contains(CLAUDE_LEGAL_URL));
        assert!(c.contains("n'est pas modifié"));
        assert!(c.contains("propre compte Claude"));
        assert!(c.contains("aucune méthode d'authentification n'est retirée"));
        assert!(c.contains("facturée directement par Anthropic"));
        assert!(c.contains("intermédiaire"));
    }

    #[test]
    fn versions_and_names() {
        assert_eq!(ant_arch("x86_64"), Some("amd64"));
        assert_eq!(ant_arch("aarch64"), Some("arm64"));
        assert_eq!(ant_arch("riscv64"), None);
        assert!(valid_version("2.9.0"));
        assert!(!valid_version("2.9"));
        assert!(!valid_version("2.9.0-rc1"));
        assert!(!valid_version("2.9.0/../../x"));
        assert!(!valid_version("v2.9.0"));
        assert_eq!(
            version_from_release_url("https://github.com/anthropics/anthropic-cli/releases/tag/v2.9.0\n").as_deref(),
            Some("2.9.0")
        );
        assert_eq!(version_from_release_url("https://github.com/anthropics/anthropic-cli/releases"), None);
        assert_eq!(version_from_release_url("https://evil/releases/tag/v1.2.3;rm"), None);
        assert_eq!(archive_name("2.9.0", "arm64"), "ant_2.9.0_linux_arm64.tar.gz");
        assert_eq!(checksums_name("2.9.0"), "ant_2.9.0_checksums.txt");
        assert_eq!(ant_destination(true, Path::new("/home/a")), PathBuf::from("/usr/local/bin/ant"));
        assert_eq!(ant_destination(false, Path::new("/home/a")), PathBuf::from("/home/a/.local/bin/ant"));
    }

    #[test]
    fn checksum_list_parsing() {
        let h1 = "a".repeat(64);
        let h2 = "0123456789abcdef".repeat(4);
        let list = format!(
            "{h1}  ant_2.9.0_linux_amd64.tar.gz\n{h2} *ant_2.9.0_linux_arm64.tar.gz\nzz  ant_2.9.0_linux_386.tar.gz\n"
        );
        assert_eq!(checksum_for(&list, "ant_2.9.0_linux_amd64.tar.gz"), Some([0xaa; 32]));
        let arm = checksum_for(&list, "ant_2.9.0_linux_arm64.tar.gz").unwrap();
        assert_eq!(arm[0], 0x01);
        assert_eq!(arm[31], 0xef);
        assert_eq!(checksum_for(&list, "ant_2.9.0_linux_386.tar.gz"), None);
        assert_eq!(checksum_for(&list, "ant_2.9.0_linux_amd64.tar"), None);
        assert_eq!(hex32(&"g".repeat(64)), None);
        let digest: [u8; 32] = Sha256::digest(b"abc").into();
        assert_eq!(
            checksum_for("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  f\n", "f"),
            Some(digest)
        );
    }

    #[test]
    fn archive_entry_selection() {
        assert_eq!(binary_entry("LICENSE\nant\ncompletions/ant.bash\n").as_deref(), Some("ant"));
        assert_eq!(binary_entry("./LICENSE\n./ant\n").as_deref(), Some("./ant"));
        assert_eq!(binary_entry("bin/ant\n../ant\nant2\n"), None);
    }

    #[tokio::test]
    async fn capture_reports_failures_without_a_shell() {
        let out = capture("/usr/bin/printf", &["%s", "a b;c"], Duration::from_secs(5)).await.unwrap();
        assert_eq!(out, b"a b;c");
        assert!(capture("/usr/bin/false", &[], Duration::from_secs(5)).await.is_err());
        assert!(capture("/nonexistent/x", &[], Duration::from_secs(5)).await.is_err());
        let e = capture("/usr/bin/sleep", &["5"], Duration::from_millis(100)).await.unwrap_err();
        assert!(e.contains("délai dépassé"));
    }
}
