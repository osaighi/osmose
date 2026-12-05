//! Outils `list_installed_apps` et `launch_app`.

use osmose_proto::broker::{APP_ID_RE, ActionResult};
use osmose_proto::wine::WineRecipe;
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::cmd::{UnitMode, spawn_user_unit};
use crate::config::Config;

/// Nombre maximal d'applications renvoyées au modèle.
const MAX_APPS: usize = 300;
/// Taille maximale d'un fichier `.desktop` lu.
const MAX_DESKTOP_FILE: u64 = 256 * 1024;

/// Entrée `[Desktop Entry]` utile.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DesktopEntry {
    pub name: String,
    pub comment: Option<String>,
    pub exec: Option<String>,
    pub is_application: bool,
    pub no_display: bool,
    pub hidden: bool,
}

/// Applique les échappements des valeurs « string » (`\s \n \t \r \\`).
fn unescape_value(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Analyse un fichier `.desktop` ; `lang` (ex. `fr`, `pt-BR`) choisit le nom localisé.
pub fn parse_desktop(content: &str, lang: &str) -> Option<DesktopEntry> {
    let lang_full = lang.replace('-', "_");
    let lang_main = lang_full.split('_').next().unwrap_or("").to_string();
    let mut in_main = false;
    let mut seen_main = false;
    let mut e = DesktopEntry::default();
    let (mut name, mut name_full, mut name_main) = (None, None, None);
    let (mut comment, mut comment_full, mut comment_main) = (None, None, None);
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            seen_main |= in_main;
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        let (key, locale) = match k.split_once('[') {
            Some((base, rest)) => (base, rest.strip_suffix(']')),
            None => (k, None),
        };
        let slot = |plain: &mut Option<String>, full: &mut Option<String>, main: &mut Option<String>| match locale {
            None => *plain = Some(unescape_value(v)),
            Some(l) if l == lang_full => *full = Some(unescape_value(v)),
            Some(l) if l == lang_main => *main = Some(unescape_value(v)),
            Some(_) => {}
        };
        match key {
            "Name" => slot(&mut name, &mut name_full, &mut name_main),
            "Comment" => slot(&mut comment, &mut comment_full, &mut comment_main),
            "Exec" if locale.is_none() => e.exec = Some(v.to_string()),
            "Type" if locale.is_none() => e.is_application = v == "Application",
            "NoDisplay" if locale.is_none() => e.no_display = v.eq_ignore_ascii_case("true"),
            "Hidden" if locale.is_none() => e.hidden = v.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    if !seen_main {
        return None;
    }
    e.name = name_full.or(name_main).or(name)?.chars().take(120).collect();
    e.comment = comment_full.or(comment_main).or(comment).map(|c| c.chars().take(200).collect());
    Some(e)
}

/// Codes de champ de la spécification (retirés de la ligne de commande).
const FIELD_CODES: &str = "fFuUdDnNickvm";

/// Ligne `Exec=` → arguments, sans codes de champ (`%f`, `%U`…). `None` si la ligne est invalide.
pub fn exec_argv(exec: &str) -> Option<Vec<String>> {
    let exec = unescape_value(exec);
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut has_token = false;
    let mut it = exec.chars();
    while let Some(c) = it.next() {
        if quoted {
            match c {
                '"' => quoted = false,
                '\\' => match it.next() {
                    Some(n @ ('"' | '`' | '$' | '\\')) => cur.push(n),
                    Some(n) => {
                        cur.push('\\');
                        cur.push(n);
                    }
                    None => return None,
                },
                _ => cur.push(c),
            }
        } else {
            match c {
                '"' => {
                    quoted = true;
                    has_token = true;
                }
                ' ' | '\t' | '\n' => {
                    if has_token || !cur.is_empty() {
                        args.push(std::mem::take(&mut cur));
                        has_token = false;
                    }
                }
                _ => cur.push(c),
            }
        }
    }
    if quoted {
        return None;
    }
    if has_token || !cur.is_empty() {
        args.push(cur);
    }
    let mut out = Vec::new();
    for a in args {
        let pure_code = a.len() == 2 && a.starts_with('%') && FIELD_CODES.contains(&a[1..]);
        if pure_code {
            continue;
        }
        let mut s = String::with_capacity(a.len());
        let mut chars = a.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                s.push(c);
                continue;
            }
            // « %% » donne « % » ; tout autre code de champ (ou invalide) est retiré.
            if chars.next() == Some('%') {
                s.push('%');
            }
        }
        out.push(s);
    }
    if out.first().is_none_or(|p| p.is_empty()) {
        return None;
    }
    Some(out)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinuxApp {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WindowsApp {
    pub app_id: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_exe: Option<String>,
    pub fixes: usize,
}

fn read_limited(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_DESKTOP_FILE {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Applications graphiques visibles (les répertoires suivants remplacent les précédents).
pub fn linux_apps(dirs: &[PathBuf], lang: &str) -> Vec<LinuxApp> {
    let mut by_id: BTreeMap<String, Option<LinuxApp>> = BTreeMap::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for ent in rd.flatten() {
            let path = ent.path();
            let Some(id) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".desktop")) else {
                continue;
            };
            if id.is_empty() || id.len() > 200 {
                continue;
            }
            let Some(entry) = read_limited(&path).and_then(|c| parse_desktop(&c, lang)) else { continue };
            let visible = entry.is_application && !entry.no_display && !entry.hidden;
            // Une entrée de l'utilisateur masquée (Hidden/NoDisplay) masque aussi celle du système.
            by_id.insert(
                id.to_string(),
                visible.then(|| LinuxApp { id: id.to_string(), name: entry.name, comment: entry.comment }),
            );
        }
    }
    let mut apps: Vec<LinuxApp> = by_id.into_values().flatten().collect();
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// Applications Windows : préfixes Wine et recettes mémorisées.
pub fn windows_apps(prefixes: &Path, recipes: &Path) -> Vec<WindowsApp> {
    let mut by_id: BTreeMap<String, WindowsApp> = BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(prefixes) {
        for ent in rd.flatten() {
            let Some(id) = ent.file_name().to_str().map(str::to_string) else { continue };
            if APP_ID_RE.is_match(&id) && ent.path().is_dir() {
                by_id.insert(id.clone(), WindowsApp { app_id: id.clone(), display_name: id, main_exe: None, fixes: 0 });
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(recipes) {
        for ent in rd.flatten() {
            let path = ent.path();
            let Some(id) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".toml")) else {
                continue;
            };
            if !APP_ID_RE.is_match(id) {
                continue;
            }
            let Some(recipe) = read_limited(&path).and_then(|c| toml::from_str::<WineRecipe>(&c).ok()) else {
                continue;
            };
            let display = if recipe.display_name.trim().is_empty() { id.to_string() } else { recipe.display_name };
            by_id.insert(
                id.to_string(),
                WindowsApp {
                    app_id: id.to_string(),
                    display_name: display.chars().take(120).collect(),
                    main_exe: recipe.main_exe.map(|m| m.chars().take(260).collect()),
                    fixes: recipe.fixes.len(),
                },
            );
        }
    }
    by_id.into_values().collect()
}

fn matches(filter: &str, fields: &[&str]) -> bool {
    let f = filter.to_lowercase();
    fields.iter().any(|x| x.to_lowercase().contains(&f))
}

pub fn list_action(cfg: &Config, filter: Option<&str>, lang: &str) -> ActionResult {
    let filter = filter.map(str::trim).filter(|f| !f.is_empty());
    let mut linux = linux_apps(&cfg.app_dirs, lang);
    let mut windows = windows_apps(&cfg.wine_prefixes, &cfg.wine_recipes);
    if let Some(f) = filter {
        linux.retain(|a| matches(f, &[&a.id, &a.name, a.comment.as_deref().unwrap_or("")]));
        windows.retain(|a| matches(f, &[&a.app_id, &a.display_name]));
    }
    let truncated = linux.len() > MAX_APPS;
    linux.truncate(MAX_APPS);
    let mut r = ActionResult::ok(format!(
        "{} application{} Linux, {} application{} Windows.",
        linux.len(),
        if linux.len() > 1 { "s" } else { "" },
        windows.len(),
        if windows.len() > 1 { "s" } else { "" }
    ));
    r.data = Some(json!({ "linux": linux, "windows": windows, "truncated": truncated }));
    r
}

/// Fichier `.desktop` d'une application (le répertoire de l'utilisateur l'emporte).
pub fn find_desktop(dirs: &[PathBuf], id: &str) -> Option<PathBuf> {
    dirs.iter().rev().map(|d| d.join(format!("{id}.desktop"))).find(|p| p.is_file())
}

pub async fn launch(cfg: &Config, desktop_id: &str, lang: &str) -> ActionResult {
    let Some(path) = find_desktop(&cfg.app_dirs, desktop_id) else {
        return ActionResult::err(format!("Application « {desktop_id} » introuvable."));
    };
    let Some(entry) = read_limited(&path).and_then(|c| parse_desktop(&c, lang)) else {
        return ActionResult::err(format!("Entrée de l'application « {desktop_id} » illisible."));
    };
    if !entry.is_application || entry.hidden {
        return ActionResult::err(format!("« {desktop_id} » n'est pas une application lançable."));
    }
    let argv: Vec<OsString> = if cfg.gtk_launch.is_file() {
        vec![cfg.gtk_launch.clone().into_os_string(), desktop_id.into()]
    } else {
        match entry.exec.as_deref().and_then(exec_argv) {
            Some(a) => a.into_iter().map(OsString::from).collect(),
            None => return ActionResult::err(format!("Commande de lancement de « {desktop_id} » invalide.")),
        }
    };
    match spawn_user_unit(cfg, &argv, UnitMode::Detached).await {
        Ok(()) => {
            let mut r = ActionResult::ok(format!("{} est en cours d'ouverture.", entry.name));
            r.data = Some(json!({ "desktop_id": desktop_id, "name": entry.name }));
            r
        }
        Err(e) => ActionResult::err(format!("Impossible d'ouvrir {} : {e}", entry.name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const GIMP: &str = "[Desktop Entry]\nType=Application\nName=GNU Image Manipulation Program\nName[fr]=Programme de manipulation d'images GNU\nComment=Create images\nComment[fr_FR]=Créer des images\nExec=gimp-2.10 %U\nIcon=gimp\n\n[Desktop Action new]\nName=New Window\nExec=gimp --new\n";

    #[test]
    fn desktop_parsing_and_locale() {
        let e = parse_desktop(GIMP, "fr").unwrap();
        assert_eq!(e.name, "Programme de manipulation d'images GNU");
        assert_eq!(e.comment.as_deref(), Some("Create images"), "fr_FR ne correspond pas à « fr »");
        assert_eq!(e.exec.as_deref(), Some("gimp-2.10 %U"), "l'action secondaire n'écrase pas Exec");
        assert!(e.is_application && !e.no_display);
        let e = parse_desktop(GIMP, "fr-FR").unwrap();
        assert_eq!(e.comment.as_deref(), Some("Créer des images"));
        let e = parse_desktop(GIMP, "de").unwrap();
        assert_eq!(e.name, "GNU Image Manipulation Program");
        assert!(parse_desktop("Name=x\n", "fr").is_none());
        assert!(parse_desktop("[Desktop Entry]\nType=Application\n", "fr").is_none(), "nom obligatoire");
    }

    #[test]
    fn exec_tokenizer() {
        assert_eq!(exec_argv("gimp-2.10 %U").unwrap(), ["gimp-2.10"]);
        assert_eq!(exec_argv("foo --file=%f --x %%y").unwrap(), ["foo", "--file=", "--x", "%y"]);
        assert_eq!(
            exec_argv(r#""/opt/My App/run" --name "a \"b\" c" %F"#).unwrap(),
            ["/opt/My App/run", "--name", "a \"b\" c"]
        );
        assert_eq!(exec_argv(r#"sh -c "echo \\$HOME""#).unwrap(), ["sh", "-c", "echo $HOME"]);
        // « \s » est une espace après déséchappement : elle sépare les arguments.
        assert_eq!(exec_argv("a\\sb c").unwrap(), ["a", "b", "c"]);
        assert_eq!(exec_argv("prog \"\"").unwrap(), ["prog", ""]);
        assert!(exec_argv("\"unterminated").is_none());
        assert!(exec_argv("%U").is_none());
        assert!(exec_argv("   ").is_none());
    }

    #[test]
    fn listing_with_overrides_and_wine() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        let user = dir.path().join("user");
        std::fs::create_dir_all(&sys).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(sys.join("gimp.desktop"), GIMP).unwrap();
        std::fs::write(
            sys.join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=H\nNoDisplay=true\nExec=h\n",
        )
        .unwrap();
        std::fs::write(sys.join("calc.desktop"), "[Desktop Entry]\nType=Application\nName=Calculatrice\nExec=calc\n")
            .unwrap();
        std::fs::write(sys.join("link.desktop"), "[Desktop Entry]\nType=Link\nName=L\nURL=x\n").unwrap();
        // L'utilisateur masque « calc » et renomme gimp.
        std::fs::write(
            user.join("calc.desktop"),
            "[Desktop Entry]\nType=Application\nName=Calculatrice\nHidden=true\n",
        )
        .unwrap();
        std::fs::write(user.join("gimp.desktop"), "[Desktop Entry]\nType=Application\nName=Mon GIMP\nExec=gimp\n")
            .unwrap();
        let apps = linux_apps(&[sys.clone(), user.clone()], "fr");
        assert_eq!(apps, vec![LinuxApp { id: "gimp".into(), name: "Mon GIMP".into(), comment: None }]);

        let prefixes = dir.path().join("wine");
        let recipes = dir.path().join("recipes");
        std::fs::create_dir_all(prefixes.join("notepad-plus-plus")).unwrap();
        std::fs::create_dir_all(prefixes.join("Bad Name")).unwrap();
        std::fs::create_dir_all(&recipes).unwrap();
        std::fs::write(
            recipes.join("notepad-plus-plus.toml"),
            "app_id = \"notepad-plus-plus\"\ndisplay_name = \"Notepad++\"\nmain_exe = 'C:\\Program Files\\Notepad++\\notepad++.exe'\n[[fixes]]\nkind = \"winetricks\"\nverb = \"corefonts\"\n",
        )
        .unwrap();
        let win = windows_apps(&prefixes, &recipes);
        assert_eq!(win.len(), 1);
        assert_eq!(win[0].display_name, "Notepad++");
        assert_eq!(win[0].fixes, 1);

        let mut cfg = Config::under(dir.path());
        cfg.app_dirs = vec![sys, user];
        cfg.wine_prefixes = prefixes;
        cfg.wine_recipes = recipes;
        let r = list_action(&cfg, Some("NOTEPAD"), "fr");
        let data = r.data.unwrap();
        assert_eq!(data["linux"].as_array().unwrap().len(), 0);
        assert_eq!(data["windows"][0]["app_id"], "notepad-plus-plus");
        assert!(find_desktop(&cfg.app_dirs, "gimp").unwrap().starts_with(dir.path().join("user")));
    }

    #[tokio::test]
    async fn launch_falls_back_to_exec_without_systemd_run() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::under(dir.path());
        let apps = dir.path().join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        let marker = dir.path().join("launched");
        std::fs::write(
            apps.join("touchy.desktop"),
            format!("[Desktop Entry]\nType=Application\nName=Touchy\nExec=/usr/bin/touch {} %U\n", marker.display()),
        )
        .unwrap();
        cfg.app_dirs = vec![apps];
        let r = launch(&cfg, "touchy", "fr").await;
        assert!(r.ok, "{}", r.message);
        for _ in 0..100 {
            if marker.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(marker.exists(), "l'application a été lancée");
        assert!(!launch(&cfg, "absent", "fr").await.ok);
    }
}
