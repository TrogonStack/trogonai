//! Native provider route table assembly.
//!
//! The gateway, codex, and grok bundles are composed here; configured routes resolve through definitions loaded from settings and the shared Chat Completions factory in `trogonai-harness-gateway`.

use trogonai_harness_interaction::app_provider_set::{ProviderBundle, ProviderSet};

/// The native provider table with the configured-provider factory wired.
#[must_use]
pub fn native(gateway: ProviderBundle, codex: ProviderBundle, grok: ProviderBundle) -> ProviderSet<'static> {
    ProviderSet::native(gateway, codex, grok)
}
