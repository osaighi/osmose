//! Outil `search_packages` : `apt-cache search -- <mots>` (30 résultats au plus).

use std::ffi::OsString;
use std::time::Duration;

use osmose_proto::broker::ActionResult;
use serde::Serialize;
use serde_json::json;

use super::cmd;
use crate::config::Config;

pub const MAX_RESULTS: usize = 30;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Package {
    pub name: String,
    pub description: String,
}

/// Lignes « nom - description » → paquets (au plus `max`) et indicateur de troncature.
pub fn parse_search(out: &str, max: usize) -> (Vec<Package>, bool) {
    let mut v = Vec::new();
    let mut total = 0;
    for line in out.lines() {
        let Some((name, desc)) = line.split_once(" - ") else { continue };
        let name = name.trim();
        if name.is_empty() || name.len() > 100 || name.contains(char::is_whitespace) {
            continue;
        }
        total += 1;
        if v.len() < max {
            v.push(Package { name: name.to_string(), description: desc.trim().chars().take(160).collect() });
        }
    }
    (v, total > max)
}

/// Arguments : chaque mot séparément, après `--` (aucune option injectable).
pub fn search_args(query: &str) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec!["search".into(), "--".into()];
    a.extend(query.split_whitespace().take(10).map(OsString::from));
    a
}

pub async fn search(cfg: &Config, query: &str) -> ActionResult {
    let args = search_args(query);
    if args.len() <= 2 {
        return ActionResult::err("Recherche vide.");
    }
    let out = match cmd::run(&cfg.apt_cache, &args, Duration::from_secs(30), 512 * 1024).await {
        Ok(o) if o.success => o,
        Ok(_) => return ActionResult::err("La recherche dans le catalogue a échoué."),
        Err(e) => return ActionResult::err(format!("Catalogue des paquets indisponible : {e}")),
    };
    let (pkgs, truncated) = parse_search(&String::from_utf8_lossy(&out.stdout), MAX_RESULTS);
    let mut r = ActionResult::ok(if pkgs.is_empty() {
        format!("Aucun paquet ne correspond à « {query} ».")
    } else {
        format!(
            "{} paquet{} trouvé{}.",
            pkgs.len(),
            if pkgs.len() > 1 { "s" } else { "" },
            if pkgs.len() > 1 { "s" } else { "" }
        )
    });
    r.data = Some(json!({ "packages": pkgs, "truncated": truncated }));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_apt_cache_output() {
        let out = "gimp - GNU Image Manipulation Program\nkrita - painting application\nnot a result\n bad name - x\n";
        let (v, trunc) = parse_search(out, 30);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], Package { name: "gimp".into(), description: "GNU Image Manipulation Program".into() });
        assert!(!trunc);
        let many: String = (0..40).map(|i| format!("p{i} - d\n")).collect();
        let (v, trunc) = parse_search(&many, 30);
        assert_eq!(v.len(), 30);
        assert!(trunc);
    }

    #[test]
    fn arguments_are_separated_after_double_dash() {
        let a = search_args("image   editor");
        assert_eq!(a, ["search", "--", "image", "editor"]);
        // Une tentative d'option reste un mot de recherche.
        assert_eq!(search_args("x -o=y")[3], "-o=y");
    }

    #[tokio::test]
    async fn search_with_fake_apt_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::under(dir.path());
        let fake = dir.path().join("apt-cache");
        std::fs::write(&fake, "#!/bin/sh\n[ \"$1\" = search ] && [ \"$2\" = -- ] || exit 3\necho \"$3 - premier\"\necho \"$4 - second\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        cfg.apt_cache = fake;
        let r = search(&cfg, "gimp krita").await;
        assert!(r.ok, "{}", r.message);
        let d = r.data.unwrap();
        assert_eq!(d["packages"][0]["name"], "gimp");
        assert_eq!(d["packages"][1]["name"], "krita");
        let missing = search(&Config::under(dir.path()), "x").await;
        assert!(!missing.ok);
    }
}
