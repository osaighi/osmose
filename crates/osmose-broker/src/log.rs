//! Journalisation minimale sur stderr.
//!
//! Sous systemd (`SyslogIdentifier=osmose-broker`), chaque ligne de stderr devient une entrée
//! du journal ; le préfixe `<N>` (niveau syslog) n'est ajouté que si `JOURNAL_STREAM` est
//! défini (stderr relié à journald). Les retours à la ligne sont neutralisés pour qu'une
//! donnée ne puisse pas forger de fausse entrée.
//!
//! Règle : ne jamais journaliser de clé, de jeton, ni de données `user_only`.

use std::io::Write;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Err = 3,
    Warning = 4,
    Notice = 5,
    Info = 6,
}

fn journal_prefix() -> bool {
    static P: OnceLock<bool> = OnceLock::new();
    *P.get_or_init(|| std::env::var_os("JOURNAL_STREAM").is_some())
}

/// Remplace les caractères de contrôle (dont `\n`) par des espaces.
pub fn single_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

pub fn write(level: Level, msg: &str) {
    let line = single_line(msg);
    let mut err = std::io::stderr().lock();
    let _ = if journal_prefix() { writeln!(err, "<{}>{}", level as u8, line) } else { writeln!(err, "{line}") };
}

#[macro_export]
macro_rules! log_info {
    ($($t:tt)*) => { $crate::log::write($crate::log::Level::Info, &format!($($t)*)) };
}

#[macro_export]
macro_rules! log_warn {
    ($($t:tt)*) => { $crate::log::write($crate::log::Level::Warning, &format!($($t)*)) };
}

#[macro_export]
macro_rules! log_err {
    ($($t:tt)*) => { $crate::log::write($crate::log::Level::Err, &format!($($t)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_are_neutralized() {
        assert_eq!(single_line("a\nb\r\tc\u{1b}[31m"), "a b  c [31m");
    }
}
