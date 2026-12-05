//! Construction des commandes Wine (jamais de shell : programme + arguments séparés).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use osmose_proto::wine::{DllMode, WineFix, WineRecipe};

use crate::recipe::virtual_desktop;

/// Taille du bureau virtuel.
pub const VIRTUAL_DESKTOP_SIZE: &str = "1280x800";

/// Emplacements connus de `wine` (paquets Debian, Hangover) — chemins absolus uniquement.
pub const WINE_CANDIDATES: &[&str] = &["/usr/bin/wine", "/usr/lib/wine/wine64", "/usr/lib/wine/wine"];
/// Emplacements connus de `winetricks`.
pub const WINETRICKS_CANDIDATES: &[&str] = &["/usr/bin/winetricks", "/usr/local/bin/winetricks"];

/// Binaires disponibles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tools {
    pub wine: Option<PathBuf>,
    pub winetricks: Option<PathBuf>,
}

fn first_executable(candidates: &[&str]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false))
}

impl Tools {
    /// Recherche des binaires aux emplacements connus.
    pub fn detect() -> Self {
        Self { wine: first_executable(WINE_CANDIDATES), winetricks: first_executable(WINETRICKS_CANDIDATES) }
    }
}

/// Commande à exécuter (programme absolu, arguments séparés, environnement ajouté).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(String, OsString)>,
    pub cwd: Option<PathBuf>,
}

impl CmdSpec {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self { program: program.into(), args: Vec::new(), env: Vec::new(), cwd: None }
    }

    pub fn arg(mut self, a: impl AsRef<OsStr>) -> Self {
        self.args.push(a.as_ref().to_os_string());
        self
    }

    pub fn env(mut self, k: &str, v: impl AsRef<OsStr>) -> Self {
        self.env.push((k.to_string(), v.as_ref().to_os_string()));
        self
    }

    pub fn get_env(&self, k: &str) -> Option<&OsStr> {
        self.env.iter().rev().find(|(key, _)| key == k).map(|(_, v)| v.as_os_str())
    }

    /// Commande `std::process` correspondante (pas de shell).
    pub fn to_command(&self) -> std::process::Command {
        let mut c = std::process::Command::new(&self.program);
        c.args(&self.args);
        for (k, v) in &self.env {
            c.env(k, v);
        }
        if let Some(d) = &self.cwd {
            c.current_dir(d);
        }
        c
    }
}

/// Exécute des commandes (remplaçable par un faux dans les tests).
pub trait Runner {
    /// Exécute et attend ; renvoie le code de sortie (`128 + signal` si tué).
    fn run(&self, cmd: &CmdSpec) -> std::io::Result<i32>;

    /// Comme [`Runner::run`], sorties standard et d'erreur ajoutées au fichier `log` (journal).
    fn run_logged(&self, cmd: &CmdSpec, log: &std::fs::File) -> std::io::Result<i32> {
        let _ = log;
        self.run(cmd)
    }

    /// Comme [`Runner::run_logged`] (journal facultatif), avec une durée maximale : au-delà,
    /// le processus est tué (`SIGKILL` ; dans le bac à sable, bwrap emporte tous ses
    /// processus avec lui) et l'erreur est de type [`std::io::ErrorKind::TimedOut`].
    fn run_bounded(&self, cmd: &CmdSpec, log: Option<&std::fs::File>, limit: Duration) -> std::io::Result<i32> {
        let _ = limit;
        match log {
            Some(l) => self.run_logged(cmd, l),
            None => self.run(cmd),
        }
    }
}

/// Exécution réelle (stdin fermé, sorties héritées).
pub struct SystemRunner;

pub fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

impl Runner for SystemRunner {
    fn run(&self, cmd: &CmdSpec) -> std::io::Result<i32> {
        let status = cmd.to_command().stdin(std::process::Stdio::null()).status()?;
        Ok(exit_code(status))
    }

    fn run_logged(&self, cmd: &CmdSpec, log: &std::fs::File) -> std::io::Result<i32> {
        let status = cmd
            .to_command()
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .status()?;
        Ok(exit_code(status))
    }

    fn run_bounded(&self, cmd: &CmdSpec, log: Option<&std::fs::File>, limit: Duration) -> std::io::Result<i32> {
        let mut c = cmd.to_command();
        c.stdin(std::process::Stdio::null());
        if let Some(l) = log {
            c.stdout(l.try_clone()?).stderr(l.try_clone()?);
        }
        let mut child = c.spawn()?;
        let start = std::time::Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(exit_code(status));
            }
            if start.elapsed() >= limit {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "délai dépassé"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Environnement commun à toutes les commandes Wine d'un préfixe.
pub fn base_env(spec: CmdSpec, prefix: &Path) -> CmdSpec {
    spec.env("WINEPREFIX", prefix)
        .env("WINEARCH", "win64")
        // Moins de bruit dans les journaux ; les erreurs (err:) restent visibles.
        .env("WINEDEBUG", "fixme-all")
}

/// Lettre(s) d'ordre de chargement pour `WINEDLLOVERRIDES`.
fn override_letters(mode: DllMode) -> &'static str {
    match mode {
        DllMode::Native => "n",
        DllMode::Builtin => "b",
        DllMode::NativeBuiltin => "n,b",
        DllMode::BuiltinNative => "b,n",
        DllMode::Disabled => "",
    }
}

/// Valeur de `WINEDLLOVERRIDES` pour la recette (`None` si aucune substitution).
pub fn dll_overrides(recipe: &WineRecipe) -> Option<String> {
    let parts: Vec<String> = recipe
        .fixes
        .iter()
        .filter(|f| f.validate().is_ok())
        .filter_map(|f| match f {
            WineFix::DllOverride { dll, mode } => Some(format!("{dll}={}", override_letters(*mode))),
            _ => None,
        })
        .collect();
    if parts.is_empty() { None } else { Some(parts.join(";")) }
}

/// Chemin Windows (lecteur `Z:` = racine Unix) d'un chemin Unix absolu.
pub fn windows_path(path: &Path) -> OsString {
    let mut s = OsString::from("Z:");
    s.push(path.as_os_str().to_string_lossy().replace('/', "\\"));
    s
}

/// Type de fichier Windows lancé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Exe,
    Msi,
    Batch,
    /// Raccourci Windows (`.lnk`), ouvert par `start /wait /unix`.
    Shortcut,
}

/// Type d'après l'extension (`None` : non pris en charge).
pub fn kind_of(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    match ext.as_str() {
        "exe" | "com" | "scr" => Some(Kind::Exe),
        "msi" => Some(Kind::Msi),
        "bat" | "cmd" => Some(Kind::Batch),
        "lnk" => Some(Kind::Shortcut),
        _ => None,
    }
}

/// Commande de lancement d'une application avec sa recette.
pub fn plan_run(wine: &Path, prefix: &Path, recipe: &WineRecipe, exe: &Path, kind: Kind, args: &[OsString]) -> CmdSpec {
    let mut spec = base_env(CmdSpec::new(wine), prefix);
    if let Some(ov) = dll_overrides(recipe) {
        spec = spec.env("WINEDLLOVERRIDES", ov);
    }
    if virtual_desktop(recipe) {
        spec = spec.arg("explorer").arg(format!("/desktop={},{VIRTUAL_DESKTOP_SIZE}", recipe.app_id));
    }
    spec = match kind {
        // `wine <chemin Unix>` sans bureau virtuel ; explorer attend un chemin Windows.
        Kind::Exe if virtual_desktop(recipe) => spec.arg(windows_path(exe)),
        Kind::Exe => spec.arg(exe),
        Kind::Msi => spec.arg("msiexec").arg("/i").arg(windows_path(exe)),
        Kind::Batch => spec.arg("cmd").arg("/c").arg(windows_path(exe)),
        Kind::Shortcut => spec.arg("start").arg("/wait").arg("/unix").arg(exe),
    };
    for a in args {
        spec = spec.arg(a);
    }
    spec.cwd = exe.parent().map(Path::to_path_buf);
    spec
}

/// Erreur de préparation d'un correctif (message français).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixError(pub String);

/// Commandes appliquant `fix` au préfixe (vide : correctif seulement mémorisé).
pub fn fix_commands(tools: &Tools, prefix: &Path, fix: &WineFix) -> Result<Vec<CmdSpec>, FixError> {
    fix.validate().map_err(|e| FixError(e.0))?;
    let wine = || {
        tools.wine.clone().ok_or_else(|| {
            FixError("Wine n'est pas installé : installez-le d'abord (compatibilité applications Windows).".into())
        })
    };
    Ok(match fix {
        WineFix::Winetricks { verb } => {
            let wt = tools.winetricks.clone().ok_or_else(|| {
                FixError(format!(
                    "Le composant « {verb} » nécessite winetricks, qui n'est pas installé sur ce système."
                ))
            })?;
            let w = wine()?;
            vec![base_env(CmdSpec::new(wt), prefix).env("WINE", &w).arg("-q").arg(verb)]
        }
        WineFix::DllOverride { dll, mode } => vec![
            base_env(CmdSpec::new(wine()?), prefix)
                .arg("reg")
                .arg("add")
                .arg("HKCU\\Software\\Wine\\DllOverrides")
                .arg("/v")
                .arg(dll)
                .arg("/d")
                .arg(mode.wine_value())
                .arg("/f"),
        ],
        WineFix::WindowsVersion { version } => {
            vec![base_env(CmdSpec::new(wine()?), prefix).arg("winecfg").arg("-v").arg(version.wine_arg())]
        }
        WineFix::VirtualDesktop { .. } => Vec::new(),
    })
}

/// Applique `fix` (toutes les commandes doivent réussir).
pub fn apply_fix(runner: &dyn Runner, tools: &Tools, prefix: &Path, fix: &WineFix) -> Result<(), FixError> {
    for cmd in fix_commands(tools, prefix, fix)? {
        let name = cmd.program.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match runner.run(&cmd) {
            Ok(0) => {}
            Ok(code) => {
                return Err(FixError(format!("{name} a échoué (code {code}) en appliquant : {}.", fix.describe_fr())));
            }
            Err(e) => return Err(FixError(format!("Impossible de lancer {name} : {e}."))),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmose_proto::wine::WindowsVersion;
    use std::cell::RefCell;

    struct FakeRunner {
        calls: RefCell<Vec<CmdSpec>>,
        code: i32,
    }

    impl Runner for FakeRunner {
        fn run(&self, cmd: &CmdSpec) -> std::io::Result<i32> {
            self.calls.borrow_mut().push(cmd.clone());
            Ok(self.code)
        }
    }

    fn tools() -> Tools {
        Tools { wine: Some("/usr/bin/wine".into()), winetricks: Some("/usr/bin/winetricks".into()) }
    }

    fn strs(v: &[OsString]) -> Vec<String> {
        v.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn winetricks_argv() {
        let p = Path::new("/home/u/.local/share/osmose/wine/app");
        let cmds = fix_commands(&tools(), p, &WineFix::Winetricks { verb: "corefonts".into() }).unwrap();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].program, PathBuf::from("/usr/bin/winetricks"));
        assert_eq!(strs(&cmds[0].args), ["-q", "corefonts"]);
        assert_eq!(cmds[0].get_env("WINEPREFIX").unwrap(), p.as_os_str());
        assert_eq!(cmds[0].get_env("WINE").unwrap(), "/usr/bin/wine");
        assert_eq!(cmds[0].get_env("WINEARCH").unwrap(), "win64");
    }

    #[test]
    fn registry_and_version_argv() {
        let p = Path::new("/pfx");
        let c = fix_commands(&tools(), p, &WineFix::DllOverride { dll: "d3d9".into(), mode: DllMode::NativeBuiltin })
            .unwrap();
        assert_eq!(c[0].program, PathBuf::from("/usr/bin/wine"));
        assert_eq!(
            strs(&c[0].args),
            ["reg", "add", "HKCU\\Software\\Wine\\DllOverrides", "/v", "d3d9", "/d", "native,builtin", "/f"]
        );
        let c = fix_commands(&tools(), p, &WineFix::DllOverride { dll: "xinput1_3".into(), mode: DllMode::Disabled })
            .unwrap();
        assert_eq!(strs(&c[0].args)[6], "", "désactivée = valeur vide");
        let c = fix_commands(&tools(), p, &WineFix::WindowsVersion { version: WindowsVersion::Win81 }).unwrap();
        assert_eq!(strs(&c[0].args), ["winecfg", "-v", "win81"]);
        assert!(fix_commands(&tools(), p, &WineFix::VirtualDesktop { enabled: true }).unwrap().is_empty());
    }

    #[test]
    fn invalid_fixes_never_reach_the_runner() {
        let r = FakeRunner { calls: RefCell::new(vec![]), code: 0 };
        for bad in [
            WineFix::Winetricks { verb: "corefonts; rm -rf ~".into() },
            WineFix::Winetricks { verb: "--help".into() },
            WineFix::DllOverride { dll: "../../x".into(), mode: DllMode::Native },
            WineFix::DllOverride { dll: "a b".into(), mode: DllMode::Native },
        ] {
            assert!(apply_fix(&r, &tools(), Path::new("/pfx"), &bad).is_err());
        }
        assert!(r.calls.borrow().is_empty());
    }

    #[test]
    fn missing_tools_give_french_errors() {
        let none = Tools { wine: None, winetricks: None };
        let e = fix_commands(&none, Path::new("/p"), &WineFix::Winetricks { verb: "tahoma".into() }).unwrap_err();
        assert!(e.0.contains("winetricks"), "{}", e.0);
        let e = fix_commands(&none, Path::new("/p"), &WineFix::WindowsVersion { version: WindowsVersion::Win10 })
            .unwrap_err();
        assert!(e.0.contains("Wine n'est pas installé"));
        // Le bureau virtuel ne demande rien.
        assert!(fix_commands(&none, Path::new("/p"), &WineFix::VirtualDesktop { enabled: false }).is_ok());
    }

    #[test]
    fn apply_reports_failures() {
        let ok = FakeRunner { calls: RefCell::new(vec![]), code: 0 };
        apply_fix(&ok, &tools(), Path::new("/p"), &WineFix::WindowsVersion { version: WindowsVersion::Win7 }).unwrap();
        assert_eq!(ok.calls.borrow().len(), 1);
        let ko = FakeRunner { calls: RefCell::new(vec![]), code: 3 };
        let e =
            apply_fix(&ko, &tools(), Path::new("/p"), &WineFix::Winetricks { verb: "vcrun2022".into() }).unwrap_err();
        assert!(e.0.contains("code 3") && e.0.contains("winetricks"), "{}", e.0);
    }

    fn recipe(fixes: Vec<WineFix>) -> WineRecipe {
        WineRecipe { app_id: "my-app".into(), display_name: "My App".into(), fixes, ..WineRecipe::default() }
    }

    #[test]
    fn run_plan_applies_recipe() {
        let wine = Path::new("/usr/bin/wine");
        let prefix = Path::new("/home/u/.local/share/osmose/wine/my-app");
        let exe = Path::new("/home/u/Téléchargements/My App.exe");
        let args = vec![OsString::from("--x"), OsString::from("a b")];

        let plain = plan_run(wine, prefix, &recipe(vec![]), exe, Kind::Exe, &args);
        assert_eq!(plain.program, wine);
        assert_eq!(strs(&plain.args), ["/home/u/Téléchargements/My App.exe", "--x", "a b"]);
        assert_eq!(plain.get_env("WINEDLLOVERRIDES"), None);
        assert_eq!(plain.get_env("WINEARCH").unwrap(), "win64");
        assert_eq!(plain.cwd.as_deref(), Some(Path::new("/home/u/Téléchargements")));

        let r = recipe(vec![
            WineFix::DllOverride { dll: "d3d9".into(), mode: DllMode::Native },
            WineFix::DllOverride { dll: "xinput1_3".into(), mode: DllMode::Disabled },
            WineFix::VirtualDesktop { enabled: true },
        ]);
        let vd = plan_run(wine, prefix, &r, exe, Kind::Exe, &[]);
        assert_eq!(vd.get_env("WINEDLLOVERRIDES").unwrap(), "d3d9=n;xinput1_3=");
        assert_eq!(
            strs(&vd.args),
            ["explorer", "/desktop=my-app,1280x800", "Z:\\home\\u\\Téléchargements\\My App.exe"]
        );

        let msi = plan_run(wine, prefix, &recipe(vec![]), Path::new("/h/setup.msi"), Kind::Msi, &[]);
        assert_eq!(strs(&msi.args), ["msiexec", "/i", "Z:\\h\\setup.msi"]);
        let bat = plan_run(wine, prefix, &recipe(vec![]), Path::new("/h/go.bat"), Kind::Batch, &[]);
        assert_eq!(strs(&bat.args), ["cmd", "/c", "Z:\\h\\go.bat"]);
        let lnk = plan_run(wine, prefix, &recipe(vec![]), Path::new("/h/App.lnk"), Kind::Shortcut, &[]);
        assert_eq!(strs(&lnk.args), ["start", "/wait", "/unix", "/h/App.lnk"]);
    }

    #[test]
    fn kinds_by_extension() {
        assert_eq!(kind_of(Path::new("a.EXE")), Some(Kind::Exe));
        assert_eq!(kind_of(Path::new("a.msi")), Some(Kind::Msi));
        assert_eq!(kind_of(Path::new("a.Bat")), Some(Kind::Batch));
        assert_eq!(kind_of(Path::new("Jeu.lnk")), Some(Kind::Shortcut));
        assert_eq!(kind_of(Path::new("a.sh")), None);
        assert_eq!(kind_of(Path::new("noext")), None);
    }

    #[test]
    fn bounded_runs_are_killed_at_their_limit_and_logged() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("journal.log");
        let log = std::fs::File::create(&log_path).unwrap();
        let ok = CmdSpec::new("/bin/sh").arg("-c").arg("echo sortie; echo erreur >&2; exit 3");
        assert_eq!(SystemRunner.run_bounded(&ok, Some(&log), Duration::from_secs(20)).unwrap(), 3);
        let text = std::fs::read_to_string(&log_path).unwrap();
        assert!(text.contains("sortie") && text.contains("erreur"), "{text}");
        let start = std::time::Instant::now();
        let slow = CmdSpec::new("/bin/sleep").arg("30");
        let err = SystemRunner.run_bounded(&slow, None, Duration::from_millis(300)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    }
}
