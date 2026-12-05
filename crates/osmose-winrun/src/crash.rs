//! Détection des signatures de plantage dans la sortie d'erreur de Wine.

/// Type de problème reconnu dans le journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signature {
    /// `wine: Unhandled exception 0x… in thread …` / `Unhandled exception: page fault …`
    UnhandledException,
    /// `wine: Unhandled page fault on read access to …`
    PageFault,
    /// `wine: Unhandled stack overflow`
    StackOverflow,
    /// `err:module:import_dll Library X not found` : DLL Windows manquante.
    MissingDll(String),
    /// `wine: failed to load …`, `could not load …` : démarrage impossible.
    LoadFailure,
    /// `Application could not be started` (ShellExecuteEx).
    NotStarted,
}

impl Signature {
    /// Description en anglais (destinée au prompt de diagnostic).
    pub fn describe_en(&self) -> String {
        match self {
            Self::UnhandledException => "unhandled exception (crash)".into(),
            Self::PageFault => "unhandled page fault (invalid memory access)".into(),
            Self::StackOverflow => "stack overflow".into(),
            Self::MissingDll(dll) => format!("missing Windows library {dll}"),
            Self::LoadFailure => "Wine failed to load a core component".into(),
            Self::NotStarted => "the application could not be started".into(),
        }
    }

    /// Le programme s'est-il vraisemblablement arrêté à cause de ce problème ?
    pub fn is_fatal(&self) -> bool {
        !matches!(self, Self::MissingDll(_))
    }
}

/// Nom de DLL (lettres, chiffres, `._-`, 64 caractères max), sinon `None`.
fn dll_name(s: &str) -> Option<String> {
    let s = s.trim_matches(|c| c == '"' || c == '\'' || c == 'L');
    let s = s.trim_matches('"');
    if !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        Some(s.to_ascii_lowercase())
    } else {
        None
    }
}

/// Analyse une ligne de la sortie d'erreur de Wine.
pub fn detect(line: &str) -> Option<Signature> {
    if line.contains("Unhandled page fault") {
        return Some(Signature::PageFault);
    }
    if line.contains("Unhandled stack overflow") {
        return Some(Signature::StackOverflow);
    }
    if line.contains("Unhandled exception") {
        if line.contains("page fault") {
            return Some(Signature::PageFault);
        }
        return Some(Signature::UnhandledException);
    }
    if let Some(i) = line.find("import_dll Library ") {
        let rest = &line[i + "import_dll Library ".len()..];
        if let Some(name) = rest.split_whitespace().next().and_then(dll_name) {
            return Some(Signature::MissingDll(name));
        }
    }
    if line.starts_with("wine: failed to load") || line.starts_with("wine: could not load") {
        return Some(Signature::LoadFailure);
    }
    if line.contains("Application could not be started") {
        return Some(Signature::NotStarted);
    }
    None
}

/// Ensemble de signatures vues pendant une exécution (sans doublon, borné).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Findings {
    pub signatures: Vec<Signature>,
}

impl Findings {
    pub fn observe(&mut self, line: &str) {
        if let Some(sig) = detect(line)
            && !self.signatures.contains(&sig)
            && self.signatures.len() < 16
        {
            self.signatures.push(sig);
        }
    }

    /// Un plantage a-t-il été détecté ?
    pub fn crashed(&self) -> bool {
        self.signatures.iter().any(Signature::is_fatal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_signatures() {
        assert_eq!(
            detect("wine: Unhandled page fault on read access to 00000000 at address 00401000 (thread 0024)"),
            Some(Signature::PageFault)
        );
        assert_eq!(
            detect("wine: Unhandled exception 0xc0000409 in thread 24 at address 0000000140001234 (thread 0024)"),
            Some(Signature::UnhandledException)
        );
        assert_eq!(
            detect(
                "Unhandled exception: page fault on write access to 0x00000000 in 64-bit code (0x0000000140001010)."
            ),
            Some(Signature::PageFault)
        );
        assert_eq!(detect("wine: Unhandled stack overflow at address 7BC4B7A4"), Some(Signature::StackOverflow));
        assert_eq!(
            detect("0024:err:module:import_dll Library MSVCP140.dll (which is needed by L\"C:\\\\app.exe\") not found"),
            Some(Signature::MissingDll("msvcp140.dll".into()))
        );
        assert_eq!(
            detect("wine: failed to load L\"\\\\??\\\\C:\\\\windows\\\\syswow64\\\\ntdll.dll\" error c0000135"),
            Some(Signature::LoadFailure)
        );
        assert_eq!(
            detect("Application could not be started, or no application associated with the specified file."),
            Some(Signature::NotStarted)
        );
    }

    #[test]
    fn ignores_noise() {
        for l in [
            "0024:fixme:ntdll:NtQuerySystemInformation info_class SYSTEM_PERFORMANCE_INFORMATION",
            "002c:err:setupapi:do_file_copyW Unsupported style(s) 0x10",
            "wine: created the configuration directory '/home/u/.wine'",
            "",
            "import_dll Library $(rm -rf ~) not found",
        ] {
            assert_eq!(detect(l), None, "{l}");
        }
    }

    #[test]
    fn findings_deduplicate_and_classify() {
        let mut f = Findings::default();
        f.observe("err:module:import_dll Library d3dx9_43.dll (which is needed by …) not found");
        assert!(!f.crashed(), "une DLL manquante seule n'est pas un plantage");
        f.observe("wine: Unhandled page fault on read access to 00000000");
        f.observe("wine: Unhandled page fault on read access to 00000000");
        assert!(f.crashed());
        assert_eq!(f.signatures.len(), 2);
        assert_eq!(f.signatures[0].describe_en(), "missing Windows library d3dx9_43.dll");
    }
}
