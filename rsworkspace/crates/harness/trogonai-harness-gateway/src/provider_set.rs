//! Per-route gateway bundles and the shared route table shape.

use crate::capabilities::Capabilities;
use crate::chat_completions::{ConfiguredProviderBundle, ConfiguredProviderSpec};
use trogonai_harness_types::{ByProvider, ProviderId};

/// How a route authenticates to its upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthStrategy {
    /// Vercel AI Gateway credentials.
    Vercel,
    /// ChatGPT subscription credentials.
    Chatgpt,
    /// Grok subscription credentials.
    Grok,
}

/// Route-specific feature flags beside the catalog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RouteCapabilities {
    /// Whether the runtime search is wired on this route.
    pub trogonai_search: bool,
    /// Whether vision may fall back through this route.
    pub vision_fallback: bool,
}

/// Assumes nothing about a model when the catalog is unavailable.
#[must_use]
pub fn empty_model_capabilities(_model: &str) -> Capabilities {
    Capabilities::default()
}

/// Selects one route's bundle from a table keyed by [`ProviderId`].
#[must_use]
pub fn select<T>(routes: &ByProvider<T>, provider: ProviderId) -> Option<&T> {
    routes.get(provider)
}

/// Builds one configured provider bundle from a spec.
pub type ConfiguredBundleFn = fn(&ConfiguredProviderSpec) -> ConfiguredProviderBundle;

/// Selects one configured provider bundle when `provider` names a configured route.
#[must_use]
pub fn select_configured(
    lookup: impl FnOnce(&str) -> Option<ConfiguredProviderSpec>,
    configured_fn: ConfiguredBundleFn,
    provider: ProviderId,
) -> Option<ConfiguredProviderBundle> {
    if !matches!(provider, ProviderId::Configured(_)) {
        return None;
    }
    lookup(provider.label()).map(|spec| configured_fn(&spec))
}

#[cfg(test)]
mod tests;
