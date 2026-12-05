//! Fournisseurs IA : un par type, construits à la demande avec `osmose_ai::build_provider`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use osmose_ai::Provider;
use osmose_proto::assistant::{AiSettings, ProviderKind};

/// Fabrique de fournisseurs (remplaçable dans les tests).
pub type ProviderFactory = Arc<dyn Fn(ProviderKind, &AiSettings) -> Box<dyn Provider> + Send + Sync>;

/// Fabrique de production.
pub fn default_factory() -> ProviderFactory {
    Arc::new(osmose_ai::build_provider)
}

pub struct Providers {
    factory: ProviderFactory,
    built: Mutex<HashMap<ProviderKind, Arc<dyn Provider>>>,
}

impl Providers {
    pub fn new(factory: ProviderFactory) -> Self {
        Self { factory, built: Mutex::new(HashMap::new()) }
    }

    /// Fournisseur `kind` (construit au premier usage, puis conservé).
    pub fn get(&self, kind: ProviderKind, settings: &AiSettings) -> Arc<dyn Provider> {
        let mut m = self.built.lock().unwrap();
        m.entry(kind).or_insert_with(|| Arc::from((self.factory)(kind, settings))).clone()
    }

    /// Nombre de fournisseurs construits (mesure de légèreté dans les tests).
    pub fn built_count(&self) -> usize {
        self.built.lock().unwrap().len()
    }
}

/// Nom de fournisseur accepté sur D-Bus (`ProviderKind::as_str`).
pub fn parse_kind(s: &str) -> Result<ProviderKind, String> {
    ProviderKind::parse(s).ok_or_else(|| {
        let names: Vec<&str> = ProviderKind::ALL.iter().map(|k| k.as_str()).collect();
        format!(
            "Fournisseur inconnu : « {} » (valeurs : {}).",
            s.chars().take(40).collect::<String>(),
            names.join(", ")
        )
    })
}
