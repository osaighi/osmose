//! Recettes par application (`wine-recipes/<app_id>.toml`, `osmose_proto::wine::WineRecipe`).

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use osmose_proto::wine::{WineFix, WineRecipe};

use crate::appid;
use crate::fsutil::{ensure_private_dir, write_atomic};

/// Nombre maximal de correctifs mémorisés par application.
pub const MAX_FIXES: usize = 32;

/// Accès aux recettes d'un répertoire.
#[derive(Debug, Clone)]
pub struct RecipeStore {
    dir: PathBuf,
}

/// Erreur de lecture/écriture d'une recette (message français).
#[derive(Debug)]
pub struct RecipeError(pub String);

impl std::fmt::Display for RecipeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RecipeError {}

/// Deux correctifs portent-ils sur le même réglage (le plus récent remplace l'ancien) ?
pub fn same_target(a: &WineFix, b: &WineFix) -> bool {
    match (a, b) {
        (WineFix::Winetricks { verb: x }, WineFix::Winetricks { verb: y }) => x == y,
        (WineFix::DllOverride { dll: x, .. }, WineFix::DllOverride { dll: y, .. }) => x == y,
        (WineFix::WindowsVersion { .. }, WineFix::WindowsVersion { .. }) => true,
        (WineFix::VirtualDesktop { .. }, WineFix::VirtualDesktop { .. }) => true,
        _ => false,
    }
}

/// Ajoute `fix` à la recette (remplace un correctif portant sur le même réglage, en le
/// déplaçant en fin de liste pour garder l'ordre d'application).
pub fn push_fix(recipe: &mut WineRecipe, fix: WineFix) {
    recipe.fixes.retain(|f| !same_target(f, &fix));
    recipe.fixes.push(fix);
    while recipe.fixes.len() > MAX_FIXES {
        recipe.fixes.remove(0);
    }
}

/// Le bureau virtuel est-il demandé par la recette ?
pub fn virtual_desktop(recipe: &WineRecipe) -> bool {
    recipe
        .fixes
        .iter()
        .rev()
        .find_map(|f| match f {
            WineFix::VirtualDesktop { enabled } => Some(*enabled),
            _ => None,
        })
        .unwrap_or(false)
}

impl RecipeStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Répertoire par défaut (`paths::wine_recipes_dir()`).
    pub fn default_dir() -> Self {
        Self::new(osmose_proto::paths::wine_recipes_dir())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self, app_id: &str) -> Result<PathBuf, RecipeError> {
        if !appid::is_valid(app_id) {
            return Err(RecipeError(format!("Identifiant d'application invalide : « {app_id} ».")));
        }
        Ok(self.dir.join(format!("{app_id}.toml")))
    }

    /// Recette existante, ou `None`.
    pub fn load(&self, app_id: &str) -> Result<Option<WineRecipe>, RecipeError> {
        let path = self.path(app_id)?;
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(RecipeError(format!("Recette illisible ({}) : {e}.", path.display())));
            }
        };
        let mut recipe: WineRecipe = toml::from_str(&text)
            .map_err(|e| RecipeError(format!("Recette invalide ({}) : {}", path.display(), e.message())))?;
        // Une recette modifiée à la main ne doit pas contourner la liste fermée.
        recipe.fixes.retain(|f| f.validate().is_ok());
        recipe.app_id = app_id.to_string();
        Ok(Some(recipe))
    }

    /// Recette existante ou recette vide pour `app_id`.
    pub fn load_or_new(&self, app_id: &str, display_name: &str) -> Result<WineRecipe, RecipeError> {
        Ok(self.load(app_id)?.unwrap_or_else(|| WineRecipe {
            app_id: app_id.to_string(),
            display_name: display_name.to_string(),
            ..WineRecipe::default()
        }))
    }

    /// Enregistre la recette de façon atomique.
    pub fn save(&self, recipe: &WineRecipe) -> Result<(), RecipeError> {
        let path = self.path(&recipe.app_id)?;
        ensure_private_dir(&self.dir, 0o700)
            .map_err(|e| RecipeError(format!("Répertoire des recettes indisponible : {e}.")))?;
        let text =
            toml::to_string_pretty(recipe).map_err(|e| RecipeError(format!("Recette non sérialisable : {e}.")))?;
        write_atomic(&path, text.as_bytes(), 0o644)
            .map_err(|e| RecipeError(format!("Recette non enregistrée ({}) : {e}.", path.display())))
    }

    /// Ajoute un correctif à la recette (lecture-modification-écriture sous verrou exclusif,
    /// écriture atomique). Renvoie la recette enregistrée.
    pub fn append_fix(&self, app_id: &str, display_name: &str, fix: WineFix) -> Result<WineRecipe, RecipeError> {
        fix.validate().map_err(|e| RecipeError(e.0))?;
        self.update(app_id, display_name, |r| push_fix(r, fix))
    }

    /// Modifie la recette (créée si besoin) sous verrou exclusif, puis l'enregistre de façon
    /// atomique. Renvoie la recette enregistrée.
    pub fn update(
        &self,
        app_id: &str,
        display_name: &str,
        change: impl FnOnce(&mut WineRecipe),
    ) -> Result<WineRecipe, RecipeError> {
        self.path(app_id)?;
        ensure_private_dir(&self.dir, 0o700)
            .map_err(|e| RecipeError(format!("Répertoire des recettes indisponible : {e}.")))?;
        let lock_path = self.dir.join(".lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| RecipeError(format!("Verrou des recettes indisponible : {e}.")))?;
        lock.lock().map_err(|e| RecipeError(format!("Verrou des recettes indisponible : {e}.")))?;
        let mut recipe = self.load_or_new(app_id, display_name)?;
        change(&mut recipe);
        recipe.app_id = app_id.to_string();
        self.save(&recipe)?;
        drop(lock);
        Ok(recipe)
    }

    /// Identifiants des recettes présentes (triés).
    pub fn list_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.strip_suffix(".toml").filter(|id| appid::is_valid(id)).map(str::to_string)
            })
            .collect();
        ids.sort();
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmose_proto::wine::{DllMode, WindowsVersion};

    fn store() -> (tempfile::TempDir, RecipeStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = RecipeStore::new(dir.path().join("wine-recipes"));
        (dir, s)
    }

    #[test]
    fn roundtrip() {
        let (_d, s) = store();
        assert!(s.load("app").unwrap().is_none());
        let r = WineRecipe {
            app_id: "app".into(),
            display_name: "Mon Appli".into(),
            main_exe: Some("C:\\Program Files\\App\\app.exe".into()),
            fixes: vec![
                WineFix::Winetricks { verb: "corefonts".into() },
                WineFix::DllOverride { dll: "d3d9".into(), mode: DllMode::NativeBuiltin },
                WineFix::WindowsVersion { version: WindowsVersion::Win7 },
                WineFix::VirtualDesktop { enabled: true },
            ],
            win32_only: false,
        };
        s.save(&r).unwrap();
        assert_eq!(s.load("app").unwrap().unwrap(), r);
        assert_eq!(s.list_ids(), vec!["app".to_string()]);
    }

    #[test]
    fn append_is_atomic_and_deduplicates() {
        let (_d, s) = store();
        s.append_fix("game", "Game", WineFix::WindowsVersion { version: WindowsVersion::Win7 }).unwrap();
        s.append_fix("game", "Ignored", WineFix::Winetricks { verb: "d3dx9".into() }).unwrap();
        s.append_fix("game", "Ignored", WineFix::WindowsVersion { version: WindowsVersion::Win10 }).unwrap();
        let r = s.append_fix("game", "Ignored", WineFix::Winetricks { verb: "d3dx9".into() }).unwrap();
        assert_eq!(r.display_name, "Game", "le nom initial est conservé");
        assert_eq!(
            r.fixes,
            vec![
                WineFix::WindowsVersion { version: WindowsVersion::Win10 },
                WineFix::Winetricks { verb: "d3dx9".into() },
            ]
        );
        assert_eq!(s.load("game").unwrap().unwrap(), r);
        // Seuls la recette et le verrou existent (pas de fichier temporaire oublié).
        let mut names: Vec<_> =
            fs::read_dir(s.dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, vec![".lock".to_string(), "game.toml".to_string()]);
    }

    #[test]
    fn concurrent_appends_do_not_lose_fixes() {
        let (_d, s) = store();
        let verbs = ["corefonts", "tahoma", "vcrun2005", "vcrun2008", "vcrun2010", "vcrun2012", "gdiplus", "msxml3"];
        std::thread::scope(|scope| {
            for v in verbs {
                let s = s.clone();
                scope.spawn(move || s.append_fix("conc", "Conc", WineFix::Winetricks { verb: v.into() }).unwrap());
            }
        });
        let r = s.load("conc").unwrap().unwrap();
        assert_eq!(r.fixes.len(), verbs.len());
    }

    #[test]
    fn rejects_invalid_ids_and_fixes() {
        let (_d, s) = store();
        assert!(s.append_fix("../evil", "x", WineFix::VirtualDesktop { enabled: true }).is_err());
        assert!(s.append_fix("ok", "x", WineFix::Winetricks { verb: "rm -rf".into() }).is_err());
        assert!(s.load("Bad").is_err());
        assert!(!s.dir().join("ok.toml").exists());
    }

    #[test]
    fn hand_edited_recipe_cannot_smuggle_fixes() {
        let (_d, s) = store();
        fs::create_dir_all(s.dir()).unwrap();
        fs::write(
            s.dir().join("x.toml"),
            "app_id = \"other\"\ndisplay_name = \"X\"\n[[fixes]]\nkind = \"winetricks\"\nverb = \"evil; rm\"\n[[fixes]]\nkind = \"virtual_desktop\"\nenabled = true\n",
        )
        .unwrap();
        let r = s.load("x").unwrap().unwrap();
        assert_eq!(r.app_id, "x");
        assert_eq!(r.fixes, vec![WineFix::VirtualDesktop { enabled: true }]);
        assert!(virtual_desktop(&r));
        fs::write(s.dir().join("y.toml"), "not = [valid").unwrap();
        assert!(s.load("y").is_err());
    }

    #[test]
    fn virtual_desktop_uses_last_value() {
        let mut r = WineRecipe::default();
        assert!(!virtual_desktop(&r));
        push_fix(&mut r, WineFix::VirtualDesktop { enabled: true });
        assert!(virtual_desktop(&r));
        push_fix(&mut r, WineFix::VirtualDesktop { enabled: false });
        assert!(!virtual_desktop(&r));
        assert_eq!(r.fixes.len(), 1);
    }

    #[test]
    fn fix_count_is_bounded() {
        let mut r = WineRecipe::default();
        for i in 0..(MAX_FIXES + 10) {
            push_fix(&mut r, WineFix::DllOverride { dll: format!("dll{i}"), mode: DllMode::Native });
        }
        assert_eq!(r.fixes.len(), MAX_FIXES);
        assert_eq!(
            r.fixes.last().unwrap(),
            &WineFix::DllOverride { dll: format!("dll{}", MAX_FIXES + 9), mode: DllMode::Native }
        );
    }
}
