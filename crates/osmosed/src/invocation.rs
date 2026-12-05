//! Invocations reçues de l'extérieur (`RequestConfirmation`, `ExecuteTool`).
//!
//! Une `ToolInvocation` désérialisée directement contourne les contrôles de
//! `parse_tool_call` (chemins, recherches, identifiants…). On la reconvertit donc en
//! appel d'outil (nom + arguments du catalogue), on la repasse dans `parse_tool_call` et on
//! exige le même résultat : la validation est exactement celle des appels du modèle.

use osmose_proto::broker::BrokerAction;
use osmose_proto::profile::Theme;
use osmose_proto::tools::{LocalAction, ToolInvocation, parse_tool_call};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Taille maximale d'une invocation JSON reçue.
pub const MAX_INVOCATION: usize = 64 * 1024;

/// Nom d'outil du catalogue et arguments équivalents à une invocation.
/// `None` : invocation sans outil correspondant (ex. `Broker(WineFixApply)`).
pub fn to_tool_call(inv: &ToolInvocation) -> Option<(&'static str, Value)> {
    use BrokerAction as B;
    use LocalAction as L;
    Some(match inv {
        ToolInvocation::Broker(a) => match a {
            B::PackagesInstall { packages } => ("install_packages", json!({ "packages": packages })),
            B::PackagesRemove { packages } => ("remove_packages", json!({ "packages": packages })),
            B::WineInstall {} => ("install_wine", json!({})),
            B::RemoteAddDevice { name } => ("remote_add_device", json!({ "name": name })),
            B::RemoteRevokeDevice { name } => ("remote_revoke_device", json!({ "name": name })),
            B::RemoteListDevices {} => ("remote_list_devices", json!({})),
            B::RemoteLockdown { enabled } => ("remote_lockdown", json!({ "enabled": enabled })),
            B::SetTimezone { timezone } => ("set_timezone", json!({ "timezone": timezone })),
            B::SetLocale { locale } => ("set_locale", json!({ "locale": locale })),
            B::SetKeyboard { layout, variant } => ("set_keyboard", json!({ "layout": layout, "variant": variant })),
            B::CleanSystem {} => ("clean_system", json!({})),
            B::RestartService { service } => ("restart_service", json!({ "service": service })),
            B::JournalTail { unit, priority, lines } => {
                ("read_journal", json!({ "unit": unit, "priority": priority, "lines": lines }))
            }
            B::FailedUnits {} => ("failed_units", json!({})),
            B::WineFixApply { .. } => return None,
        },
        ToolInvocation::Local(l) => match l {
            L::SystemInfo => ("system_info", json!({})),
            L::ListInstalledApps { filter } => ("list_installed_apps", json!({ "filter": filter })),
            L::SearchPackages { query } => ("search_packages", json!({ "query": query })),
            L::RunWindowsApp { path } => ("run_windows_app", json!({ "path": path })),
            L::WineFixApply { app_id, fix } => {
                let mut f = serde_json::to_value(fix).ok()?;
                let obj = f.as_object_mut()?;
                for k in ["verb", "dll", "mode", "version", "enabled"] {
                    obj.entry(k).or_insert(Value::Null);
                }
                ("apply_wine_fix", json!({ "app_id": app_id, "fix": f }))
            }
            L::LaunchApp { desktop_id } => ("launch_app", json!({ "desktop_id": desktop_id })),
            L::SetPreferences { theme, font_scale, favorites, remember } => (
                "set_preferences",
                json!({
                    "theme": theme.map(theme_str),
                    "font_scale": font_scale,
                    "favorites": favorites,
                    "remember": remember,
                }),
            ),
        },
    })
}

pub fn theme_str(t: Theme) -> &'static str {
    match t {
        Theme::Light => "light",
        Theme::Dark => "dark",
        Theme::Auto => "auto",
    }
}

/// Analyse et revalide une invocation JSON externe. Renvoie aussi le nom d'outil.
pub fn parse_external(json: &str) -> Result<(ToolInvocation, &'static str), String> {
    if json.len() > MAX_INVOCATION {
        return Err("Invocation trop volumineuse.".into());
    }
    let inv: ToolInvocation = serde_json::from_str(json).map_err(|e| format!("Invocation invalide : {e}"))?;
    let (name, args) = to_tool_call(&inv).ok_or_else(|| "Action non disponible par cette interface.".to_string())?;
    let reparsed = parse_tool_call(name, &args).map_err(|e| e.0)?;
    if reparsed != inv {
        return Err("Invocation non canonique : refusée.".into());
    }
    Ok((inv, name))
}

/// Empreinte SHA-256 de l'invocation canonique (`serde_json::to_vec` de la valeur analysée).
pub fn digest(inv: &ToolInvocation) -> [u8; 32] {
    let bytes = serde_json::to_vec(inv).unwrap_or_default();
    Sha256::digest(&bytes).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmose_proto::tools::catalog;

    /// Arguments d'exemple valides pour chaque outil du catalogue.
    fn sample_args(name: &str) -> Value {
        match name {
            "system_info" | "install_wine" | "failed_units" | "remote_list_devices" | "clean_system" => json!({}),
            "list_installed_apps" => json!({"filter": "calc"}),
            "search_packages" => json!({"query": "image editor"}),
            "install_packages" | "remove_packages" => json!({"packages": ["gimp", "inkscape"]}),
            "run_windows_app" => json!({"path": "/home/u/setup.exe"}),
            "apply_wine_fix" => {
                json!({"app_id": "notepad", "fix": {"kind": "dll_override", "verb": null, "dll": "d3d9", "mode": "native", "version": null, "enabled": null}})
            }
            "launch_app" => json!({"desktop_id": "org.gnome.Calculator"}),
            "read_journal" => json!({"unit": "xrdp.service", "priority": 3, "lines": 50}),
            "remote_add_device" | "remote_revoke_device" => json!({"name": "laptop"}),
            "remote_lockdown" => json!({"enabled": true}),
            "set_timezone" => json!({"timezone": "Europe/Paris"}),
            "set_locale" => json!({"locale": "fr_FR.UTF-8"}),
            "set_keyboard" => json!({"layout": "fr", "variant": "oss"}),
            "restart_service" => json!({"service": "xrdp-sesman"}),
            "set_preferences" => {
                json!({"theme": "dark", "font_scale": 1.25, "favorites": ["gimp"], "remember": "likes dark themes"})
            }
            other => panic!("outil sans exemple : {other}"),
        }
    }

    #[test]
    fn every_tool_roundtrips_through_external_json() {
        for spec in catalog() {
            let inv = parse_tool_call(spec.name, &sample_args(spec.name)).unwrap();
            let json = serde_json::to_string(&inv).unwrap();
            let (back, name) = parse_external(&json).unwrap_or_else(|e| panic!("{}: {e}", spec.name));
            assert_eq!(back, inv);
            assert_eq!(name, spec.name);
            assert_eq!(digest(&back), digest(&inv));
        }
    }

    #[test]
    fn external_json_gets_tool_validation() {
        // Chemin relatif : refusé par parse_tool_call, donc aussi en externe.
        let bad = r#"{"local":{"local":"run_windows_app","path":"setup.exe"}}"#;
        assert!(parse_external(bad).is_err());
        let bad = r#"{"local":{"local":"search_packages","query":"-o Dir=/tmp"}}"#;
        assert!(parse_external(bad).is_err());
        let bad = r#"{"local":{"local":"launch_app","desktop_id":"../evil"}}"#;
        assert!(parse_external(bad).is_err());
        let bad = r#"{"broker":{"action":"packages_install","packages":["vim; reboot"]}}"#;
        assert!(parse_external(bad).is_err());
        let bad = r#"{"broker":{"action":"packages_install","packages":["vim"],"extra":1}}"#;
        assert!(parse_external(bad).is_err());
        // Le correctif Wine passe par l'outil local, jamais par le broker.
        let bad =
            r#"{"broker":{"action":"wine_fix_apply","app_id":"a","fix":{"kind":"virtual_desktop","enabled":true}}}"#;
        assert!(parse_external(bad).is_err());
        let ok = r#"{"broker":{"action":"packages_install","packages":["vim"]}}"#;
        assert!(parse_external(ok).is_ok());
    }

    #[test]
    fn digest_distinguishes_invocations() {
        let a = parse_tool_call("install_packages", &json!({"packages": ["gimp"]})).unwrap();
        let b = parse_tool_call("install_packages", &json!({"packages": ["gimp", "x"]})).unwrap();
        assert_ne!(digest(&a), digest(&b));
        // Même invocation, JSON d'entrée différemment formaté : même empreinte.
        let (p1, _) = parse_external(r#"{"broker":{"action":"packages_install","packages":["gimp"]}}"#).unwrap();
        let (p2, _) =
            parse_external("{ \"broker\" : { \"packages\" : [\"gimp\"], \"action\" : \"packages_install\" } }")
                .unwrap();
        assert_eq!(digest(&p1), digest(&p2));
    }
}
