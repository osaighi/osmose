//! Exécuteurs des actions du broker.
//!
//! Chaque exécuteur est **synchrone** (lancé dans un fil bloquant par le service) et ne
//! touche au système qu'à travers [`Ctx`] : exécuteur de commandes et chemins.
//! Les messages renvoyés sont en français ; ils peuvent être transmis au modèle et ne
//! contiennent jamais de clé. Les données réservées à l'utilisateur vont dans `user_only`.

use osmose_proto::broker::{ActionResult, BrokerAction};

use crate::config::Config;
use crate::runner::{Cmd, CmdOutput, CommandRunner};

pub mod packages;
pub mod remote;
pub mod system;
pub mod wine;

/// Contexte d'exécution.
pub struct Ctx<'a> {
    pub runner: &'a dyn CommandRunner,
    pub cfg: &'a Config,
}

impl Ctx<'_> {
    /// Lance une commande ; une impossibilité de lancement devient un échec lisible.
    pub fn run(&self, cmd: &Cmd) -> CmdOutput {
        match self.runner.run(cmd) {
            Ok(out) => out,
            Err(e) => CmdOutput {
                status: None,
                stdout: String::new(),
                stderr: format!("E: {} : {e}", cmd.program),
                timed_out: false,
            },
        }
    }
}

/// Exécute une action **déjà validée et autorisée**.
pub fn execute(ctx: &Ctx<'_>, action: &BrokerAction) -> ActionResult {
    use BrokerAction as B;
    match action {
        B::PackagesInstall { packages } => packages::install(ctx, packages),
        B::PackagesRemove { packages } => packages::remove(ctx, packages),
        B::WineInstall {} => wine::install(ctx),
        B::RemoteAddDevice { name } => remote::add_device(ctx, name),
        B::RemoteRevokeDevice { name } => remote::revoke_device(ctx, name),
        B::RemoteListDevices {} => remote::list_devices(ctx),
        B::RemoteLockdown { enabled } => remote::lockdown(ctx, *enabled),
        B::SetTimezone { timezone } => system::set_timezone(ctx, timezone),
        B::SetLocale { locale } => system::set_locale(ctx, locale),
        B::SetKeyboard { layout, variant } => system::set_keyboard(ctx, layout, variant.as_deref()),
        B::CleanSystem {} => system::clean(ctx),
        B::RestartService { service } => system::restart_service(ctx, *service),
        B::JournalTail { unit, priority, lines } => system::journal_tail(ctx, unit.as_deref(), *priority, *lines),
        B::FailedUnits {} => system::failed_units(ctx),
        B::WineFixApply { .. } => ActionResult::err(
            "Les correctifs Wine sont appliqués par osmose-winrun dans la session de l'utilisateur, pas par le broker système.",
        ),
    }
}

/// Coupe un texte trop long en gardant la fin (la plus utile pour un journal).
pub fn keep_tail(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut start = s.len() - max_bytes;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    // Repartir d'un début de ligne.
    if let Some(nl) = s[start..].find('\n') {
        start += nl + 1;
    }
    s[start..].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_tail_cuts_on_line_boundary() {
        let s = "ligne une\nligne deux\nligne trois\n";
        assert_eq!(keep_tail(s, 1000), s);
        assert_eq!(keep_tail(s, 15), "ligne trois\n");
        assert_eq!(keep_tail("ééééé", 3), "é");
    }
}
