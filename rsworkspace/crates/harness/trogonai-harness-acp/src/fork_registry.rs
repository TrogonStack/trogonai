//! Process-local capability handles for structurally shared kernel forks.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use trogonai_harness_agent::kernel_snapshot::KernelSnapshot;
use trogonai_harness_host::Entropy;

fn registry() -> &'static Mutex<HashMap<String, Arc<KernelSnapshot>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<KernelSnapshot>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Retains `snapshot` under an unguessable process-local capability.
#[must_use]
pub fn retain(snapshot: Arc<KernelSnapshot>, entropy: &dyn Entropy) -> String {
    let mut bytes = [0_u8; 32];
    entropy.fill(&mut bytes);
    let token = trogonai_harness_types::hex::encode(&bytes);
    registry()
        .lock()
        .expect("fork registry lock poisoned")
        .insert(token.clone(), snapshot);
    token
}

/// Clones a retained boundary without consuming the capability.
#[must_use]
pub fn resolve(token: &str) -> Option<Arc<KernelSnapshot>> {
    registry()
        .lock()
        .expect("fork registry lock poisoned")
        .get(token)
        .cloned()
}

#[cfg(test)]
mod tests;
