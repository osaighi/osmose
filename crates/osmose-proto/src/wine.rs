//! Correctifs Wine autorisés et recettes par application.
//!
//! L'IA ne peut proposer que des correctifs de cette liste fermée (jamais une commande libre).

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

use crate::broker::ValidationError;

/// Verbes winetricks autorisés (bibliothèques et polices courantes, sans pilotes GPU).
pub const WINETRICKS_ALLOWLIST: &[&str] = &[
    "corefonts",
    "tahoma",
    "vcrun2005",
    "vcrun2008",
    "vcrun2010",
    "vcrun2012",
    "vcrun2013",
    "vcrun2022",
    "dotnet40",
    "dotnet48",
    "dotnetdesktop8",
    "d3dx9",
    "d3dcompiler_47",
    "gdiplus",
    "msxml3",
    "msxml6",
    "riched20",
    "mfc42",
    "vb6run",
    "quartz",
    "xact",
    "msls31",
    "comctl32",
];

static DLL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9_]{1,32}$").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DllMode {
    Native,
    Builtin,
    NativeBuiltin,
    BuiltinNative,
    Disabled,
}

impl DllMode {
    /// Valeur pour `WINEDLLOVERRIDES` / registre.
    pub fn wine_value(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Builtin => "builtin",
            Self::NativeBuiltin => "native,builtin",
            Self::BuiltinNative => "builtin,native",
            Self::Disabled => "",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowsVersion {
    Winxp,
    Win7,
    Win8,
    Win81,
    Win10,
    Win11,
}

impl WindowsVersion {
    /// Argument de `winecfg -v` / `winetricks`.
    pub fn wine_arg(self) -> &'static str {
        match self {
            Self::Winxp => "winxp",
            Self::Win7 => "win7",
            Self::Win8 => "win8",
            Self::Win81 => "win81",
            Self::Win10 => "win10",
            Self::Win11 => "win11",
        }
    }
}

/// Correctif applicable à un préfixe Wine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WineFix {
    Winetricks {
        verb: String,
    },
    DllOverride {
        dll: String,
        mode: DllMode,
    },
    WindowsVersion {
        version: WindowsVersion,
    },
    /// Désactiver/activer le rendu « virtual desktop » (utile sous RDP pour certains jeux/outils).
    VirtualDesktop {
        enabled: bool,
    },
}

impl WineFix {
    pub fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::Winetricks { verb } => {
                if WINETRICKS_ALLOWLIST.contains(&verb.as_str()) {
                    Ok(())
                } else {
                    Err(ValidationError(format!("Verbe winetricks non autorisé : « {verb} ».")))
                }
            }
            Self::DllOverride { dll, .. } => {
                if DLL_RE.is_match(dll) {
                    Ok(())
                } else {
                    Err(ValidationError(format!("Nom de DLL invalide : « {dll} ».")))
                }
            }
            Self::WindowsVersion { .. } | Self::VirtualDesktop { .. } => Ok(()),
        }
    }

    pub fn describe_fr(&self) -> String {
        match self {
            Self::Winetricks { verb } => format!("installer le composant Windows « {verb} »"),
            Self::DllOverride { dll, mode } => format!("utiliser la DLL {dll} en mode {}", mode.wine_value()),
            Self::WindowsVersion { version } => format!("simuler Windows {}", version.wine_arg()),
            Self::VirtualDesktop { enabled: true } => "ouvrir l'application dans un bureau virtuel".into(),
            Self::VirtualDesktop { enabled: false } => "désactiver le bureau virtuel".into(),
        }
    }
}

/// Recette mémorisée pour une application (fichier `wine-recipes/<app_id>.toml`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WineRecipe {
    pub app_id: String,
    /// Nom lisible (ex. « Notepad++ »).
    pub display_name: String,
    /// Chemin de l'exécutable principal dans le préfixe (ex. `C:\Program Files\...`).
    #[serde(default)]
    pub main_exe: Option<String>,
    /// Correctifs appliqués, dans l'ordre.
    #[serde(default)]
    pub fixes: Vec<WineFix>,
    /// Le préfixe est-il 32 bits pur (rare avec WoW64) ?
    #[serde(default)]
    pub win32_only: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winetricks_allowlist_enforced() {
        assert!(WineFix::Winetricks { verb: "corefonts".into() }.validate().is_ok());
        assert!(WineFix::Winetricks { verb: "corefonts; rm -rf ~".into() }.validate().is_err());
        assert!(WineFix::DllOverride { dll: "d3d9".into(), mode: DllMode::Native }.validate().is_ok());
        assert!(WineFix::DllOverride { dll: "../x".into(), mode: DllMode::Native }.validate().is_err());
    }
}
