//! Lecture minimale d'un exécutable PE : nom de produit (`ProductName`) de la ressource de
//! version (`VS_VERSIONINFO`).
//!
//! Sert à nommer un installeur au nom générique (`setup.exe`, `install.exe`…). Le fichier
//! n'est pas digne de confiance : chaque lecture est bornée et vérifiée (aucune indexation
//! qui pourrait paniquer), seuls quelques kilo-octets sont lus, à des positions précises
//! (un installeur peut peser plusieurs gigaoctets).

use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

/// Taille maximale lue pour la ressource de version.
const MAX_VERSION_RESOURCE: u32 = 64 * 1024;
/// Nombre maximal de sections et d'entrées de répertoire de ressources examinées.
const MAX_SECTIONS: u16 = 96;
const MAX_DIR_ENTRIES: u32 = 2048;
/// Nombre maximal de blocs `VS_VERSIONINFO` parcourus.
const MAX_BLOCKS: usize = 512;
/// Longueur maximale (en caractères) du nom renvoyé.
pub const MAX_PRODUCT_NAME: usize = 80;

const RT_VERSION: u32 = 16;
const IMAGE_DIRECTORY_ENTRY_RESOURCE: u32 = 2;

/// Source lisible à une position donnée (fichier ou tampon, pour les tests).
pub trait ReadAt {
    fn size(&self) -> u64;
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()>;
}

impl ReadAt for std::fs::File {
    fn size(&self) -> u64 {
        self.metadata().map(|m| m.len()).unwrap_or(0)
    }
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        FileExt::read_exact_at(self, buf, offset)
    }
}

impl ReadAt for [u8] {
    fn size(&self) -> u64 {
        <[u8]>::len(self) as u64
    }
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        let start = usize::try_from(offset).map_err(|_| io::ErrorKind::UnexpectedEof)?;
        let src =
            start.checked_add(buf.len()).and_then(|end| self.get(start..end)).ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

fn read_vec<R: ReadAt + ?Sized>(r: &R, offset: u64, len: usize) -> Option<Vec<u8>> {
    if offset.checked_add(len as u64)? > r.size() {
        return None;
    }
    let mut buf = vec![0u8; len];
    r.read_exact_at(&mut buf, offset).ok()?;
    Some(buf)
}

fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Section : adresse virtuelle, taille et position dans le fichier.
#[derive(Debug, Clone, Copy)]
struct Section {
    va: u32,
    size: u32,
    raw: u32,
}

/// En-têtes utiles d'un PE.
struct Image {
    sections: Vec<Section>,
    resource_rva: u32,
}

impl Image {
    fn parse<R: ReadAt + ?Sized>(r: &R) -> Option<Self> {
        let dos = read_vec(r, 0, 64)?;
        if dos.get(..2)? != b"MZ" {
            return None;
        }
        let pe = u64::from(u32_at(&dos, 0x3c)?);
        let head = read_vec(r, pe, 24)?;
        if head.get(..4)? != b"PE\0\0" {
            return None;
        }
        let nsections = u16_at(&head, 6)?.min(MAX_SECTIONS);
        let opt_size = u16_at(&head, 20)?;
        let opt = read_vec(r, pe + 24, usize::from(opt_size))?;
        // Répertoires de données : PE32 (0x10b) à 96, PE32+ (0x20b) à 112.
        let (count_off, dirs_off) = match u16_at(&opt, 0)? {
            0x10b => (92, 96),
            0x20b => (108, 112),
            _ => return None,
        };
        let ndirs = u32_at(&opt, count_off)?;
        if ndirs <= IMAGE_DIRECTORY_ENTRY_RESOURCE {
            return None;
        }
        let resource_rva = u32_at(&opt, dirs_off + 8 * IMAGE_DIRECTORY_ENTRY_RESOURCE as usize)?;
        if resource_rva == 0 {
            return None;
        }
        let table = read_vec(r, pe + 24 + u64::from(opt_size), 40 * usize::from(nsections))?;
        let sections = table
            .as_chunks::<40>()
            .0
            .iter()
            .filter_map(|s| {
                let vsize = u32_at(s, 8)?;
                let raw_size = u32_at(s, 16)?;
                Some(Section { va: u32_at(s, 12)?, size: vsize.max(raw_size), raw: u32_at(s, 20)? })
            })
            .collect();
        Some(Self { sections, resource_rva })
    }

    /// Adresse virtuelle relative → position dans le fichier.
    fn offset(&self, rva: u32) -> Option<u64> {
        self.sections.iter().find_map(|s| {
            let delta = rva.checked_sub(s.va)?;
            (delta < s.size).then(|| u64::from(s.raw) + u64::from(delta))
        })
    }
}

/// Entrée de répertoire de ressources : (identifiant ou nom, décalage).
fn dir_entries<R: ReadAt + ?Sized>(r: &R, at: u64) -> Option<Vec<(u32, u32)>> {
    let head = read_vec(r, at, 16)?;
    let n = (u32::from(u16_at(&head, 12)?) + u32::from(u16_at(&head, 14)?)).min(MAX_DIR_ENTRIES);
    let raw = read_vec(r, at + 16, 8 * n as usize)?;
    raw.as_chunks::<8>().0.iter().map(|e| Some((u32_at(e, 0)?, u32_at(e, 4)?))).collect()
}

const SUBDIR: u32 = 0x8000_0000;

/// Données brutes de la ressource de version (type `RT_VERSION`, premier nom, première langue).
fn version_resource<R: ReadAt + ?Sized>(r: &R) -> Option<Vec<u8>> {
    let img = Image::parse(r)?;
    let base = img.offset(img.resource_rva)?;
    // Niveau 1 : type. Une entrée par identifiant (le bit fort désigne un nom).
    let (_, types) = dir_entries(r, base)?.into_iter().find(|(id, off)| *id == RT_VERSION && off & SUBDIR != 0)?;
    // Niveau 2 : nom (en général 1), niveau 3 : langue.
    let (_, names) = *dir_entries(r, base + u64::from(types & !SUBDIR))?.first()?;
    if names & SUBDIR == 0 {
        return None;
    }
    let (_, lang) = *dir_entries(r, base + u64::from(names & !SUBDIR))?.first()?;
    if lang & SUBDIR != 0 {
        return None;
    }
    // IMAGE_RESOURCE_DATA_ENTRY : RVA des données, taille.
    let entry = read_vec(r, base + u64::from(lang), 16)?;
    let (rva, size) = (u32_at(&entry, 0)?, u32_at(&entry, 4)?);
    read_vec(r, img.offset(rva)?, size.min(MAX_VERSION_RESOURCE) as usize)
}

fn align4(x: usize) -> usize {
    x.saturating_add(3) & !3
}

/// Bloc `VS_VERSIONINFO` / `StringFileInfo` / `StringTable` / `String`.
struct Block {
    key: String,
    value: (usize, usize),
    children: (usize, usize),
}

/// Lit le bloc commençant à `start` (décalages relatifs au début de la ressource, qui sert
/// aussi de référence d'alignement).
fn block(b: &[u8], start: usize, limit: usize) -> Option<Block> {
    let len = usize::from(u16_at(b, start)?);
    if len < 6 {
        return None;
    }
    let end = start.checked_add(len)?.min(limit).min(b.len());
    let value_len = usize::from(u16_at(b, start + 2)?);
    let text = u16_at(b, start + 4)? == 1;
    let mut key = Vec::new();
    let mut pos = start + 6;
    loop {
        if pos + 2 > end || key.len() > 64 {
            return None;
        }
        let c = u16_at(b, pos)?;
        pos += 2;
        if c == 0 {
            break;
        }
        key.push(c);
    }
    let value_start = align4(pos).min(end);
    let value_bytes = if text { value_len * 2 } else { value_len };
    let value_end = value_start.saturating_add(value_bytes).min(end);
    Some(Block {
        key: String::from_utf16_lossy(&key),
        value: (value_start, value_end),
        children: (align4(value_end).min(end), end),
    })
}

/// Blocs enfants d'une zone `(début, fin)`.
fn children(b: &[u8], (mut pos, end): (usize, usize), budget: &mut usize) -> Vec<Block> {
    let mut out = Vec::new();
    while pos < end && *budget > 0 {
        *budget -= 1;
        let Some(blk) = block(b, pos, end) else { break };
        let len = usize::from(u16_at(b, pos).unwrap_or(0));
        out.push(blk);
        pos = align4(pos + len);
    }
    out
}

/// Chaîne UTF-16LE (arrêtée au premier caractère nul).
fn utf16_value(b: &[u8], (start, end): (usize, usize)) -> String {
    let units: Vec<u16> = b
        .get(start..end)
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Valeur `key` de la table de chaînes (première table qui la contient).
pub fn version_string_in(resource: &[u8], key: &str) -> Option<String> {
    let mut budget = MAX_BLOCKS;
    let root = block(resource, 0, resource.len())?;
    if root.key != "VS_VERSION_INFO" {
        return None;
    }
    for sfi in children(resource, root.children, &mut budget) {
        if sfi.key != "StringFileInfo" {
            continue;
        }
        for table in children(resource, sfi.children, &mut budget) {
            for s in children(resource, table.children, &mut budget) {
                if s.key == key {
                    let v = clean(&utf16_value(resource, s.value));
                    if !v.is_empty() {
                        return Some(v);
                    }
                }
            }
        }
    }
    None
}

/// Texte affichable : sans caractère de contrôle, espaces réduits, borné.
fn clean(s: &str) -> String {
    let mut out = String::new();
    for word in s.split(|c: char| c.is_whitespace() || c.is_control()) {
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out.chars().take(MAX_PRODUCT_NAME).collect::<String>().trim().to_string()
}

/// `ProductName` d'une source PE, s'il existe.
pub fn product_name_from<R: ReadAt + ?Sized>(r: &R) -> Option<String> {
    version_string_in(&version_resource(r)?, "ProductName")
}

/// `ProductName` de l'exécutable `path`, s'il existe.
pub fn product_name(path: &Path) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    product_name_from(&f)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/windows").join(name);
        std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    #[test]
    fn reads_product_name_of_pe32_and_pe32_plus() {
        // Ressource produite par windres (tests/fixtures/windows/product.rc).
        for name in ["setup32.exe", "setup64.exe"] {
            let data = fixture(name);
            assert_eq!(product_name_from(&data[..]).as_deref(), Some("Osmose Éditeur++"), "{name}");
            let res = version_resource(&data[..]).unwrap();
            assert_eq!(version_string_in(&res, "FileDescription").as_deref(), Some("Installeur de test d'Osmose"));
            assert_eq!(version_string_in(&res, "Absent"), None);
        }
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/windows/setup64.exe");
        assert_eq!(product_name(&p).as_deref(), Some("Osmose Éditeur++"));
    }

    #[test]
    fn executables_without_version_resource() {
        for name in ["hello64.exe", "hello32.exe", "crash64.exe"] {
            assert_eq!(product_name_from(&fixture(name)[..]), None, "{name}");
        }
        assert_eq!(product_name_from(&b"MZ"[..]), None);
        assert_eq!(product_name_from(&b""[..]), None);
        assert_eq!(product_name_from(&b"#!/bin/sh\n"[..]), None);
        assert_eq!(product_name(Path::new("/nonexistent/x.exe")), None);
    }

    #[test]
    fn truncated_or_corrupted_files_never_panic() {
        let data = fixture("setup64.exe");
        // Troncatures.
        for cut in (0..data.len()).step_by(97) {
            let _ = product_name_from(&data[..cut]);
        }
        // Octets altérés dans les en-têtes, la table des sections et les ressources.
        let res_at = data
            .windows(30)
            .position(|w| {
                w == "VS_VERSION_INFO".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>().as_slice()
            })
            .unwrap();
        let mut hot: Vec<usize> = (0..1024).collect();
        hot.extend(res_at.saturating_sub(512)..(res_at + 1024).min(data.len()));
        for &i in &hot {
            for v in [0x00, 0xff, 0x7f, 0x80] {
                let mut d = data.clone();
                d[i] = v;
                if let Some(n) = product_name_from(&d[..]) {
                    assert!(n.chars().count() <= MAX_PRODUCT_NAME);
                    assert!(!n.chars().any(char::is_control));
                }
            }
        }
    }

    #[test]
    fn version_blocks_are_bounded() {
        // Bloc racine qui se déclare plus long que la ressource : lecture bornée.
        let mut b = vec![0u8; 8];
        b[0] = 0xff;
        b[1] = 0xff;
        assert_eq!(version_string_in(&b, "ProductName"), None);
        // Longueur trop courte : refus.
        assert!(block(&[2, 0, 0, 0, 0, 0], 0, 6).is_none());
        assert_eq!(clean("  A\u{1b}[2J\tB  "), "A [2J B");
        assert_eq!(clean(&"x".repeat(500)).len(), MAX_PRODUCT_NAME);
    }
}
