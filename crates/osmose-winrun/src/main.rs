//! Point d'entrée de `osmose-winrun` (voir la documentation de la bibliothèque).

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use osmose_winrun::app::{self, Env, RunRequest};
use osmose_winrun::desktop::DbusDesktop;
use osmose_winrun::wine::SystemRunner;
use osmose_winrun::{binfmt, sandbox};

const USAGE: &str = "Usage :
  osmose-winrun run <programme.exe|.msi|.bat> [arguments…]
  osmose-winrun fix <app_id> <correctif_json>
  osmose-winrun list [--json]
  osmose-winrun <programme MZ> [arguments…]   (mode binfmt_misc)";

fn code(c: i32) -> ExitCode {
    ExitCode::from(u8::try_from(c.clamp(0, 255)).unwrap_or(1))
}

fn usage_error(msg: &str) -> ExitCode {
    eprintln!("osmose-winrun : {msg}\n\n{USAGE}");
    ExitCode::from(2)
}

async fn run(req: RunRequest) -> ExitCode {
    // binfmt_misc s'applique à tout le système : jamais de programme Windows en root.
    if nix::unistd::geteuid().is_root() {
        eprintln!("osmose-winrun : par sécurité, les programmes Windows ne sont jamais lancés en tant que root.");
        return ExitCode::from(1);
    }
    let mut env = Env::standard();
    let desk = DbusDesktop::connect().await;
    let report = app::run_app(&mut env, &desk, &SystemRunner, req).await;
    if let Some(m) = &report.message {
        eprintln!("osmose-winrun : {m}");
    }
    if let Some(rid) = &report.diagnosis_request {
        eprintln!(
            "osmose-winrun : le programme a échoué ; l'assistant Osmose analyse le problème \
             (réponse en notification ; Ctrl+C pour ne pas attendre)…"
        );
        let name = report.display_name.as_deref().unwrap_or("Application Windows");
        if let Some(text) = app::follow_diagnosis(&desk, name, rid, app::DIAGNOSIS_TIMEOUT).await {
            eprintln!("osmose-winrun : {text}");
        }
    }
    code(report.code)
}

fn list(json: bool) -> ExitCode {
    let env = Env::standard();
    let apps = app::list_apps(&env);
    let mut out = std::io::stdout().lock();
    if json {
        let _ = writeln!(out, "{}", serde_json::to_string_pretty(&apps).unwrap_or_else(|_| "[]".into()));
    } else if apps.is_empty() {
        let _ = writeln!(out, "Aucune application Windows pour l'instant.");
    } else {
        for a in apps {
            let fixes = a.fixes.iter().map(|f| f.describe_fr()).collect::<Vec<_>>().join(" ; ");
            let _ = writeln!(
                out,
                "{}\t{}\t{}{}",
                a.app_id,
                a.display_name,
                if a.has_prefix { "préfixe présent" } else { "sans préfixe" },
                if fixes.is_empty() { String::new() } else { format!("\tcorrectifs : {fixes}") }
            );
        }
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Superviseur interne, exécuté dans le bac à sable (voir `sandbox::supervise`).
    if args.first().is_some_and(|a| a == sandbox::SUPERVISOR_ARG) {
        return code(sandbox::supervise(&args[1..]));
    }
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("osmose-winrun : initialisation impossible : {e}");
            return ExitCode::from(1);
        }
    };

    // Mode binfmt_misc : `osmose-winrun <fichier MZ> [args…]`.
    if let Some((exe, rest)) = binfmt::detect(&args) {
        return rt.block_on(run(RunRequest { exe, args: rest, binfmt: true }));
    }

    let sub = args.first().and_then(|a| a.to_str()).unwrap_or("");
    match sub {
        "run" => {
            let Some(path) = args.get(1) else {
                return usage_error("chemin du programme manquant");
            };
            let req = RunRequest { exe: PathBuf::from(path), args: args[2..].to_vec(), binfmt: false };
            rt.block_on(run(req))
        }
        "fix" => {
            if args.len() != 3 {
                return usage_error("« fix » attend un identifiant et un correctif JSON");
            }
            let (Some(id), Some(json)) = (args[1].to_str(), args[2].to_str()) else {
                return usage_error("arguments non UTF-8");
            };
            match app::fix_app(&Env::standard(), &SystemRunner, id, json) {
                Ok(msg) => {
                    println!("{msg}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("osmose-winrun : {e}");
                    ExitCode::from(1)
                }
            }
        }
        "list" => match args.get(1).and_then(|a| a.to_str()) {
            None => list(false),
            Some("--json") => list(true),
            Some(other) => usage_error(&format!("option inconnue : {other}")),
        },
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        "--version" | "-V" => {
            println!("osmose-winrun {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "" => usage_error("commande manquante"),
        other => usage_error(&format!("commande inconnue ou fichier non Windows : {other}")),
    }
}
