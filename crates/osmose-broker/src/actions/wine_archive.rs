//! Extraction sûre de paquets .deb contenus dans une archive tar (Hangover pour arm64).
//!
//! Lecteur tar minimal écrit pour ce seul usage (aucune dépendance, aucun `unpack`) :
//! - seuls les membres **listés** dans `wine-sources.toml` sont extraits, par nom exact
//!   (le nom vient de la liste validée — jamais de l'archive — et ne contient ni `/` ni `..`) ;
//! - un membre listé doit être un fichier ordinaire (lien, répertoire, périphérique… refusés),
//!   présent une seule fois, de taille plafonnée ;
//! - chaque fichier est créé avec `create_new` (0600) dans un répertoire temporaire réservé à
//!   root, puis son SHA-256 est vérifié (en plus de celui de l'archive entière) ;
//! - les en-têtes d'extension (pax `x`/`g`, GNU `L`/`K`) sont lus avec une taille plafonnée ;
//! - un nom absolu ou contenant `..` dans l'archive la fait refuser entièrement (signe de
//!   falsification) ; les autres membres non listés sont ignorés sans être écrits.
//!
//! L'archive a déjà été vérifiée (SHA-256 épinglé) avant d'arriver ici : ces règles sont une
//! seconde ligne de défense, et une erreur d'analyse ne peut produire qu'un refus.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::download::hex;

/// Taille d'un bloc tar.
const BLOCK: u64 = 512;
/// Nombre maximal d'en-têtes lus (borne le temps de traitement d'une archive hostile).
pub const MAX_HEADERS: usize = 4096;
/// Taille maximale des données d'un en-tête d'extension (pax, nom long GNU).
pub const MAX_EXTENSION_BYTES: u64 = 64 * 1024;

/// Membre attendu dans l'archive.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveMember {
    /// Nom exact du fichier dans l'archive (sans répertoire), terminé par `.deb`.
    pub name: String,
    /// SHA-256 du fichier extrait (64 caractères hexadécimaux).
    pub sha256: String,
    /// Paquet Debian contenu (vérifié dans la simulation d'apt-get).
    pub package: String,
}

fn err(msg: impl std::fmt::Display) -> String {
    format!("Archive de Wine refusée : {msg}.")
}

/// Champ numérique octal d'un en-tête (espaces et NUL tolérés autour).
fn parse_octal(field: &[u8]) -> Option<u64> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        // Encodage base 256 (GNU, fichiers > 8 Gio) : jamais nécessaire ici.
        return None;
    }
    let s: Vec<u8> = field.iter().copied().skip_while(|b| *b == b' ').take_while(|b| *b != 0 && *b != b' ').collect();
    if s.is_empty() || s.len() > 12 || !s.iter().all(|b| (b'0'..=b'7').contains(b)) {
        return None;
    }
    u64::from_str_radix(std::str::from_utf8(&s).ok()?, 8).ok()
}

/// Somme de contrôle de l'en-tête (champ `chksum` compté comme 8 espaces), non signée
/// (norme) ou signée (anciennes implémentations).
fn checksum_ok(h: &[u8; 512]) -> bool {
    let Some(expected) = parse_octal(&h[148..156]) else {
        return false;
    };
    let (mut unsigned, mut signed) = (0u64, 0i64);
    for (i, b) in h.iter().enumerate() {
        let b = if (148..156).contains(&i) { b' ' } else { *b };
        unsigned += u64::from(b);
        signed += i64::from(b as i8);
    }
    expected == unsigned || i64::try_from(expected).is_ok_and(|e| e == signed)
}

/// Chaîne terminée par NUL.
fn cstr(field: &[u8]) -> &[u8] {
    field.iter().position(|b| *b == 0).map_or(field, |n| &field[..n])
}

/// Nom du membre d'après l'en-tête ustar (préfixe POSIX inclus).
fn header_name(h: &[u8; 512]) -> Vec<u8> {
    let name = cstr(&h[0..100]);
    // POSIX ustar (« ustar\0 ») : champ `prefix` ; GNU (« ustar  ») réutilise ces octets.
    if &h[257..263] == b"ustar\0" {
        let prefix = cstr(&h[345..500]);
        if !prefix.is_empty() {
            let mut full = prefix.to_vec();
            full.push(b'/');
            full.extend_from_slice(name);
            return full;
        }
    }
    name.to_vec()
}

/// Enregistrements pax (`<longueur> <clé>=<valeur>\n`) : renvoie `path` et `size`.
fn parse_pax(data: &[u8]) -> Result<(Option<Vec<u8>>, Option<u64>), String> {
    let (mut path, mut size) = (None, None);
    let mut rest = data;
    while !rest.is_empty() {
        let sp = rest.iter().position(|b| *b == b' ').ok_or_else(|| err("en-tête pax illisible"))?;
        let len: usize = std::str::from_utf8(&rest[..sp])
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > sp + 1 && *n <= rest.len())
            .ok_or_else(|| err("en-tête pax illisible"))?;
        let record = &rest[sp + 1..len];
        let record = record.strip_suffix(b"\n").ok_or_else(|| err("en-tête pax illisible"))?;
        let eq = record.iter().position(|b| *b == b'=').ok_or_else(|| err("en-tête pax illisible"))?;
        let (key, value) = (&record[..eq], &record[eq + 1..]);
        match key {
            b"path" => path = Some(value.to_vec()),
            b"size" => {
                size = Some(
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(|| err("taille pax illisible"))?,
                )
            }
            _ => {}
        }
        rest = &rest[len..];
    }
    Ok((path, size))
}

/// Nom manifestement dangereux (absolu, ou remontant d'un répertoire).
fn is_dangerous(name: &[u8]) -> bool {
    name.first() == Some(&b'/') || name.split(|b| *b == b'/' || *b == b'\\').any(|c| c == b"..")
}

fn read_exact_or_truncated(f: &mut File, buf: &mut [u8]) -> Result<(), String> {
    f.read_exact(buf).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof { err("archive tronquée") } else { err(format!("lecture : {e}")) }
    })
}

/// Lit les données (bornées) d'un en-tête d'extension.
fn read_extension(f: &mut File, size: u64) -> Result<Vec<u8>, String> {
    if size > MAX_EXTENSION_BYTES {
        return Err(err("en-tête d'extension trop volumineux"));
    }
    let mut data = vec![0u8; size as usize];
    read_exact_or_truncated(f, &mut data)?;
    Ok(data)
}

/// Copie exactement `size` octets de `src` vers un nouveau fichier `dest` (0600, `create_new`)
/// et renvoie leur SHA-256.
fn copy_member(src: &mut File, dest: &Path, size: u64) -> Result<String, String> {
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(dest)
        .map_err(|e| err(format!("création de {} impossible : {e}", dest.display())))?;
    let mut hasher = Sha256::new();
    let mut left = size;
    let mut buf = vec![0u8; 256 * 1024];
    while left > 0 {
        let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
        read_exact_or_truncated(src, &mut buf[..want])?;
        hasher.update(&buf[..want]);
        out.write_all(&buf[..want]).map_err(|e| err(format!("écriture de {} : {e}", dest.display())))?;
        left -= want as u64;
    }
    out.sync_all().map_err(|e| err(format!("écriture de {} : {e}", dest.display())))?;
    Ok(hex(&hasher.finalize()))
}

/// Extrait de `archive` les membres listés dans `dir` (répertoire vide réservé à root) et
/// renvoie leurs chemins, dans l'ordre de `members`. `members` doit avoir été validé
/// (noms sûrs et uniques, empreintes en minuscules). Toute anomalie est une erreur
/// (en français) ; les fichiers déjà extraits restent dans `dir`, que l'appelant supprime.
pub fn extract_members(
    archive: &Path,
    members: &[ArchiveMember],
    dir: &Path,
    max_member_bytes: u64,
) -> Result<Vec<PathBuf>, String> {
    let mut f = File::open(archive).map_err(|e| err(format!("ouverture : {e}")))?;
    let total = f.metadata().map_err(|e| err(format!("lecture : {e}")))?.len();
    let mut found: Vec<Option<PathBuf>> = vec![None; members.len()];
    let mut pos = 0u64;
    let mut pending_name: Option<Vec<u8>> = None;
    let mut pending_size: Option<u64> = None;
    let mut headers = 0usize;
    loop {
        if pos + BLOCK > total {
            // Fin de fichier sans blocs nuls : acceptée seulement à la frontière d'un bloc.
            if pos == total && pending_name.is_none() && pending_size.is_none() {
                break;
            }
            return Err(err("archive tronquée"));
        }
        headers += 1;
        if headers > MAX_HEADERS {
            return Err(err("trop d'entrées"));
        }
        f.seek(SeekFrom::Start(pos)).map_err(|e| err(format!("lecture : {e}")))?;
        let mut h = [0u8; 512];
        read_exact_or_truncated(&mut f, &mut h)?;
        if h.iter().all(|b| *b == 0) {
            if pending_name.is_some() || pending_size.is_some() {
                return Err(err("en-tête d'extension sans membre"));
            }
            break;
        }
        if !checksum_ok(&h) {
            return Err(err("somme de contrôle d'en-tête incorrecte"));
        }
        if &h[257..262] != b"ustar" {
            return Err(err("format tar non pris en charge"));
        }
        let typeflag = h[156];
        let header_size = parse_octal(&h[124..136]).ok_or_else(|| err("taille illisible"))?;
        let data_start = pos + BLOCK;
        let extension = matches!(typeflag, b'x' | b'g' | b'L' | b'K');
        let size = if extension { header_size } else { pending_size.take().unwrap_or(header_size) };
        let padded = size.checked_add(BLOCK - 1).map(|s| s / BLOCK * BLOCK).ok_or_else(|| err("taille illisible"))?;
        let next = data_start.checked_add(padded).ok_or_else(|| err("taille illisible"))?;
        if next > total {
            return Err(err("archive tronquée"));
        }
        match typeflag {
            b'x' => {
                let (path, psize) = parse_pax(&read_extension(&mut f, size)?)?;
                if path.is_some() {
                    pending_name = path;
                }
                if psize.is_some() {
                    pending_size = psize;
                }
            }
            b'L' => {
                let data = read_extension(&mut f, size)?;
                pending_name = Some(cstr(&data).to_vec());
            }
            b'g' | b'K' => {
                // En-tête pax global / nom de lien long : ignorés (bornés).
                read_extension(&mut f, size)?;
            }
            _ => {
                let name = pending_name.take().unwrap_or_else(|| header_name(&h));
                if is_dangerous(&name) {
                    return Err(err(format!("chemin dangereux « {} »", String::from_utf8_lossy(&name))));
                }
                if let Some(i) = members.iter().position(|m| m.name.as_bytes() == name.as_slice()) {
                    let m = &members[i];
                    if !matches!(typeflag, b'0' | 0) {
                        return Err(err(format!("« {} » n'est pas un fichier ordinaire", m.name)));
                    }
                    if found[i].is_some() {
                        return Err(err(format!("« {} » apparaît plusieurs fois", m.name)));
                    }
                    if size > max_member_bytes {
                        return Err(err(format!("« {} » est trop volumineux", m.name)));
                    }
                    let dest = dir.join(&m.name);
                    let got = copy_member(&mut f, &dest, size)?;
                    if got != m.sha256 {
                        let _ = std::fs::remove_file(&dest);
                        return Err(err(format!(
                            "empreinte SHA-256 incorrecte pour « {} » (attendu {}, obtenu {got})",
                            m.name, m.sha256
                        )));
                    }
                    found[i] = Some(dest);
                }
            }
        }
        pos = next;
    }
    let mut out = Vec::with_capacity(members.len());
    for (m, p) in members.iter().zip(found) {
        out.push(p.ok_or_else(|| err(format!("« {} » est absent", m.name)))?);
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::download::sha256_hex;

    /// En-tête ustar (POSIX ou GNU) avec somme de contrôle.
    pub fn header(name: &str, typeflag: u8, size: u64, gnu: bool) -> [u8; 512] {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..108].copy_from_slice(b"0000644\0");
        h[108..116].copy_from_slice(b"0001750\0");
        h[116..124].copy_from_slice(b"0001750\0");
        h[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
        h[136..148].copy_from_slice(b"15134120000\0");
        h[156] = typeflag;
        if gnu {
            h[257..265].copy_from_slice(b"ustar  \0");
        } else {
            h[257..263].copy_from_slice(b"ustar\0");
            h[263..265].copy_from_slice(b"00");
        }
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        h
    }

    /// Petit constructeur d'archives tar pour les tests.
    #[derive(Default)]
    pub struct TarBuilder(pub Vec<u8>);

    impl TarBuilder {
        pub fn raw(mut self, name: &str, typeflag: u8, data: &[u8]) -> Self {
            self.0.extend_from_slice(&header(name, typeflag, data.len() as u64, true));
            self.0.extend_from_slice(data);
            let pad = (512 - data.len() % 512) % 512;
            self.0.extend(std::iter::repeat_n(0u8, pad));
            self
        }
        pub fn file(self, name: &str, data: &[u8]) -> Self {
            self.raw(name, b'0', data)
        }
        pub fn pax_path(self, path: &str) -> Self {
            let body = format!("path={path}\n");
            let mut len = body.len() + 3;
            if format!("{len} {body}").len() != len {
                len += 1;
            }
            let rec = format!("{len} {body}");
            self.raw("PaxHeaders/x", b'x', rec.as_bytes())
        }
        pub fn finish(mut self) -> Vec<u8> {
            self.0.extend(std::iter::repeat_n(0u8, 1024));
            self.0
        }
    }

    fn member(name: &str, data: &[u8]) -> ArchiveMember {
        ArchiveMember { name: name.into(), sha256: sha256_hex(data), package: "p".into() }
    }

    fn extract(tar: &[u8], members: &[ArchiveMember], max: u64) -> (tempfile::TempDir, Result<Vec<PathBuf>, String>) {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.tar");
        std::fs::write(&archive, tar).unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let r = extract_members(&archive, members, &out, max);
        (dir, r)
    }

    fn out_names(dir: &tempfile::TempDir) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir.path().join("out"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn extracts_only_listed_members_and_checks_their_hashes() {
        let a = b"paquet A".repeat(300);
        let b = b"paquet B".to_vec();
        let tar = TarBuilder::default()
            .file("hangover-wine_11.0~trixie_arm64.deb", &a)
            .file("dxvk-v2.7.1.tar.gz", b"non liste")
            .file("hangover-wowbox64_11.0_arm64.deb", &b)
            .finish();
        let members =
            [member("hangover-wowbox64_11.0_arm64.deb", &b), member("hangover-wine_11.0~trixie_arm64.deb", &a)];
        let (dir, r) = extract(&tar, &members, 1 << 20);
        let paths = r.unwrap();
        assert!(paths[0].ends_with("hangover-wowbox64_11.0_arm64.deb"), "ordre de la liste");
        assert_eq!(std::fs::read(&paths[1]).unwrap(), a);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&paths[1]).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(out_names(&dir), ["hangover-wine_11.0~trixie_arm64.deb", "hangover-wowbox64_11.0_arm64.deb"]);
    }

    #[test]
    fn posix_pax_names_and_gnu_long_names_are_understood() {
        let data = b"contenu".to_vec();
        let tar = TarBuilder::default().pax_path("x.deb").file("ignored-short-name", &data).finish();
        let (_d, r) = extract(&tar, &[member("x.deb", &data)], 1 << 20);
        assert!(r.is_ok(), "{r:?}");
        let tar = TarBuilder::default().raw("././@LongLink", b'L', b"y.deb\0").file("y-short", &data).finish();
        let (_d, r) = extract(&tar, &[member("y.deb", &data)], 1 << 20);
        assert!(r.is_ok(), "{r:?}");
        // En-tête POSIX (« ustar\0 ») sans préfixe.
        let mut v = header("z.deb", b'0', data.len() as u64, false).to_vec();
        v.extend_from_slice(&data);
        v.resize(1024 + 1024, 0);
        let (_d, r) = extract(&v, &[member("z.deb", &data)], 1 << 20);
        assert!(r.is_ok(), "{r:?}");
    }

    #[test]
    fn path_traversal_is_refused_and_never_written() {
        let data = b"evil".to_vec();
        for name in ["../x.deb", "/etc/x.deb", "a/../../x.deb", "..\\x.deb"] {
            let tar = TarBuilder::default().file(name, &data).file("x.deb", &data).finish();
            let (dir, r) = extract(&tar, &[member("x.deb", &data)], 1 << 20);
            let e = r.unwrap_err();
            assert!(e.contains("chemin dangereux"), "{name}: {e}");
            assert!(out_names(&dir).is_empty());
        }
        // Un nom dans un sous-répertoire n'est pas le membre listé (nom exact).
        let tar = TarBuilder::default().file("sub/x.deb", &data).finish();
        let (dir, r) = extract(&tar, &[member("x.deb", &data)], 1 << 20);
        assert!(r.unwrap_err().contains("absent"));
        assert!(out_names(&dir).is_empty());
        // Même avec un nom pax qui tente de remonter.
        let tar = TarBuilder::default().pax_path("../../x.deb").file("x.deb", &data).finish();
        assert!(extract(&tar, &[member("x.deb", &data)], 1 << 20).1.unwrap_err().contains("chemin dangereux"));
    }

    #[test]
    fn links_directories_and_devices_are_refused() {
        for typeflag in *b"1234567S" {
            let tar = TarBuilder::default().raw("x.deb", typeflag, b"").finish();
            let (dir, r) = extract(&tar, &[member("x.deb", b"")], 1 << 20);
            assert!(r.unwrap_err().contains("n'est pas un fichier ordinaire"), "type {}", typeflag as char);
            assert!(out_names(&dir).is_empty());
        }
    }

    #[test]
    fn duplicates_oversize_mismatch_and_missing_members_are_refused() {
        let data = b"contenu".to_vec();
        let dup = TarBuilder::default().file("x.deb", &data).file("x.deb", b"autre").finish();
        assert!(extract(&dup, &[member("x.deb", &data)], 1 << 20).1.unwrap_err().contains("plusieurs fois"));
        let big = TarBuilder::default().file("x.deb", &data).finish();
        assert!(extract(&big, &[member("x.deb", &data)], 3).1.unwrap_err().contains("trop volumineux"));
        let (dir, r) = extract(&big, &[member("x.deb", b"autre contenu")], 1 << 20);
        assert!(r.unwrap_err().contains("SHA-256 incorrecte"));
        assert!(out_names(&dir).is_empty(), "fichier rejeté supprimé");
        let missing = TarBuilder::default().file("y.deb", &data).finish();
        assert!(extract(&missing, &[member("x.deb", &data)], 1 << 20).1.unwrap_err().contains("absent"));
    }

    #[test]
    fn malformed_archives_are_refused_without_panicking() {
        let data = b"contenu".to_vec();
        let good = TarBuilder::default().file("x.deb", &data).finish();
        let m = [member("x.deb", &data)];
        // Somme de contrôle fausse.
        let mut bad = good.clone();
        bad[0] ^= 1;
        assert!(extract(&bad, &m, 1 << 20).1.unwrap_err().contains("somme de contrôle"));
        // Tronquée au milieu des données, ou au milieu d'un en-tête.
        assert!(extract(&good[..600], &m, 1 << 20).1.unwrap_err().contains("tronquée"));
        assert!(extract(&good[..100], &m, 1 << 20).1.unwrap_err().contains("tronquée"));
        // Taille déclarée énorme.
        let huge = TarBuilder::default().raw("x.deb", b'0', b"").finish();
        let mut huge = huge;
        huge[124..136].copy_from_slice(b"77777777777\0");
        huge[148..156].copy_from_slice(b"        ");
        let sum: u32 = huge[..512].iter().map(|b| u32::from(*b)).sum();
        huge[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        assert!(extract(&huge, &m, 1 << 20).1.is_err());
        // En-tête d'extension trop gros, pax illisible, non-tar.
        let ext = TarBuilder::default().raw("L", b'L', &vec![b'a'; 70_000]).finish();
        assert!(extract(&ext, &m, 1 << 20).1.unwrap_err().contains("extension trop volumineux"));
        let pax = TarBuilder::default().raw("p", b'x', b"999 path=x\n").file("x.deb", &data).finish();
        assert!(extract(&pax, &m, 1 << 20).1.unwrap_err().contains("pax"));
        assert!(extract(&[b'x'; 2048], &m, 1 << 20).1.is_err());
        // Pseudo-aléatoire : jamais de panique.
        let mut seed = 0x1234_5678u32;
        for _ in 0..200 {
            let mut v = good.clone();
            for _ in 0..8 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let i = (seed as usize >> 8) % v.len();
                v[i] = (seed >> 16) as u8;
            }
            let _ = extract(&v, &m, 1 << 20);
        }
    }

    #[test]
    fn octal_fields() {
        assert_eq!(parse_octal(b"00000000644\0"), Some(0o644));
        assert_eq!(parse_octal(b"  644 \0\0\0\0\0\0"), Some(0o644));
        assert_eq!(parse_octal(b"\0\0\0\0"), None);
        assert_eq!(parse_octal(b"0000008\0"), None);
        assert_eq!(parse_octal(&[0x80, 0, 0, 1]), None);
    }
}
