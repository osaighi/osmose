//! Journal d'exécution par application (`wine-logs/<app_id>.log`), avec rotation.
//!
//! Quand le journal dépasserait [`MAX_LOG_BYTES`], il est renommé en `<app_id>.log.1`
//! (l'ancienne copie est remplacée) et un nouveau journal est ouvert : au plus
//! 2 × 2 Mo par application.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::fsutil::ensure_private_dir;

/// Taille maximale d'un journal avant rotation.
pub const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

/// Journal ouvert en ajout.
pub struct LogFile {
    path: PathBuf,
    file: File,
    size: u64,
    max: u64,
}

fn rotated(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(".1");
    PathBuf::from(p)
}

fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).mode(0o600).open(path)
}

impl LogFile {
    /// Ouvre (ou crée) `dir/<app_id>.log`.
    pub fn open(dir: &Path, app_id: &str) -> io::Result<Self> {
        Self::open_with_limit(dir, app_id, MAX_LOG_BYTES)
    }

    pub fn open_with_limit(dir: &Path, app_id: &str, max: u64) -> io::Result<Self> {
        ensure_private_dir(dir, 0o700)?;
        let path = dir.join(format!("{app_id}.log"));
        let file = open_append(&path)?;
        let size = file.metadata()?.len();
        let mut log = Self { path, file, size, max };
        if log.size >= log.max {
            log.rotate()?;
        }
        Ok(log)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Fichier sous-jacent (en ajout), pour y envoyer directement la sortie d'une commande.
    pub fn file(&self) -> &File {
        &self.file
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.file.flush()?;
        fs::rename(&self.path, rotated(&self.path))?;
        self.file = open_append(&self.path)?;
        self.size = 0;
        Ok(())
    }

    /// Ajoute `data` (rotation préalable si la limite serait dépassée).
    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        if self.size > 0 && self.size + data.len() as u64 > self.max {
            self.rotate()?;
        }
        // Une seule ligne plus grande que la limite est tronquée.
        let data = &data[..data.len().min(self.max as usize)];
        self.file.write_all(data)?;
        self.size += data.len() as u64;
        Ok(())
    }

    /// Ajoute une ligne de texte.
    pub fn line(&mut self, text: &str) -> io::Result<()> {
        let mut s = text.to_string();
        s.push('\n');
        self.write(s.as_bytes())
    }
}

/// Lit au plus `max_bytes` à la fin d'un fichier (texte UTF-8 approximatif).
fn read_tail(path: &Path, max_bytes: u64) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max_bytes);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.take(max_bytes).read_to_end(&mut buf);
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        // Première ligne probablement coupée.
        if let Some(i) = text.find('\n') {
            text.drain(..=i);
        }
    }
    text
}

/// Les `n` dernières lignes du journal (en complétant avec `<app_id>.log.1` si besoin).
pub fn tail_lines(log_path: &Path, n: usize) -> Vec<String> {
    const WINDOW: u64 = 256 * 1024;
    let mut lines: Vec<String> = read_tail(log_path, WINDOW).lines().map(str::to_string).collect();
    if lines.len() < n {
        let mut older: Vec<String> = read_tail(&rotated(log_path), WINDOW).lines().map(str::to_string).collect();
        older.append(&mut lines);
        lines = older;
    }
    let skip = lines.len().saturating_sub(n);
    lines.split_off(skip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_at_limit_and_keeps_one_old_copy() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = LogFile::open_with_limit(dir.path(), "app", 100).unwrap();
        for i in 0..10 {
            log.line(&format!("ligne {i:02} ..........")).unwrap(); // 20 octets
        }
        let cur = fs::read_to_string(dir.path().join("app.log")).unwrap();
        let old = fs::read_to_string(dir.path().join("app.log.1")).unwrap();
        assert!(cur.len() <= 100 && old.len() <= 100);
        assert!(cur.ends_with("ligne 09 ..........\n"));
        assert!(old.contains("ligne 04"), "{old}");
        assert!(!dir.path().join("app.log.2").exists());
        // Mode 0600 (le journal peut contenir des chemins personnels).
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(log.path()).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn reopening_an_oversized_log_rotates_first() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("big.log"), vec![b'x'; 300]).unwrap();
        let mut log = LogFile::open_with_limit(dir.path(), "big", 200).unwrap();
        log.line("nouveau").unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("big.log")).unwrap(), "nouveau\n");
        assert_eq!(fs::metadata(dir.path().join("big.log.1")).unwrap().len(), 300);
    }

    #[test]
    fn default_limit_is_two_megabytes() {
        assert_eq!(MAX_LOG_BYTES, 2 * 1024 * 1024);
        let dir = tempfile::tempdir().unwrap();
        let mut log = LogFile::open(dir.path(), "two").unwrap();
        let chunk = vec![b'a'; 64 * 1024];
        for _ in 0..40 {
            log.write(&chunk).unwrap(); // 2,5 Mo au total
        }
        assert!(fs::metadata(dir.path().join("two.log.1")).unwrap().len() <= MAX_LOG_BYTES);
        assert!(fs::metadata(dir.path().join("two.log")).unwrap().len() < MAX_LOG_BYTES);
    }

    #[test]
    fn tail_spans_rotated_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = LogFile::open_with_limit(dir.path(), "t", 20).unwrap();
        for i in 0..12 {
            log.line(&format!("l{i:02}")).unwrap(); // 4 octets
        }
        let tail = tail_lines(log.path(), 5);
        assert_eq!(tail, vec!["l07", "l08", "l09", "l10", "l11"]);
        let all = tail_lines(log.path(), 100);
        assert_eq!(all.last().unwrap(), "l11");
        assert!(tail_lines(&dir.path().join("absent.log"), 5).is_empty());
    }
}
