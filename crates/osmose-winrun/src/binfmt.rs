//! Mode binfmt_misc : le noyau lance `osmose-winrun <chemin-du-.exe> [args…]` quand un
//! fichier exécutable commence par la signature `MZ`
//! (voir `/usr/lib/binfmt.d/osmose-wine.conf`).

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Sous-commandes reconnues (prioritaires sur le mode binfmt pour un nom sans `/`).
pub const SUBCOMMANDS: &[&str] =
    &["run", "fix", "list", "help", "--help", "-h", "--version", "-V", crate::sandbox::SUPERVISOR_ARG];

/// Le fichier commence-t-il par la signature DOS/PE `MZ` ?
pub fn has_mz_magic(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).is_ok() && &magic == b"MZ"
}

/// Si `args` (sans `argv[0]`) correspond à une invocation binfmt, renvoie le programme
/// et ses arguments.
pub fn detect(args: &[OsString]) -> Option<(PathBuf, Vec<OsString>)> {
    let first = args.first()?;
    let is_keyword = SUBCOMMANDS.iter().any(|k| OsStr::new(k) == first.as_os_str());
    let has_slash = first.as_encoded_bytes().contains(&b'/');
    if is_keyword && !has_slash {
        return None;
    }
    let path = PathBuf::from(first);
    if path.is_file() && has_mz_magic(&path) { Some((path, args[1..].to_vec())) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn detects_mz_executables_only() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("hello.exe");
        std::fs::write(&exe, b"MZ\x90\x00rest").unwrap();
        let txt = dir.path().join("notes.txt");
        std::fs::write(&txt, b"hello").unwrap();
        let tiny = dir.path().join("tiny");
        std::fs::write(&tiny, b"M").unwrap();

        let exe_s = exe.to_str().unwrap();
        let (p, rest) = detect(&os(&[exe_s, "a b", "--flag"])).unwrap();
        assert_eq!(p, exe);
        assert_eq!(rest, os(&["a b", "--flag"]), "arguments transmis tels quels");
        assert!(detect(&os(&[txt.to_str().unwrap()])).is_none());
        assert!(detect(&os(&[tiny.to_str().unwrap()])).is_none());
        assert!(detect(&os(&[dir.path().to_str().unwrap()])).is_none(), "répertoire");
        assert!(detect(&os(&["/nonexistent/x.exe"])).is_none());
        assert!(detect(&[]).is_none());
    }

    #[test]
    fn subcommands_win_over_files_named_like_them() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("list");
        std::fs::write(&list, b"MZxx").unwrap();
        // « list » seul est toujours la sous-commande (même si un fichier MZ de ce nom
        // existe dans le répertoire courant) ; un chemin contenant « / » est un programme.
        assert!(detect(&os(&["list"])).is_none());
        assert!(detect(&os(&["run", "x.exe"])).is_none());
        let with_path = detect(&os(&[list.to_str().unwrap(), "arg"])).unwrap();
        assert_eq!(with_path.0, list);
        assert!(has_mz_magic(&list));
    }
}
