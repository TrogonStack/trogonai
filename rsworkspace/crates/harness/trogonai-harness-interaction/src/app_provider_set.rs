//! Provider route table assembly, shared by every front end.
//!
//! Each route carries the gateway-facing metadata other subsystems read through one selection, without making a front end depend on every provider implementation crate.

use trogonai_harness_config::{Definition, Registry as ConfiguredProviderRegistry};
use trogonai_harness_gateway::chat_completions::{self, ConfiguredProviderBundle, ConfiguredProviderSpec};
use trogonai_harness_gateway::{AuthStrategy, ConfiguredBundleFn, RouteCapabilities};
use trogonai_harness_types::ProviderId;

/// The optional automatic permission-review provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionReviewerProvider {
    /// Review through the selected gateway.
    Gateway,
}

/// Per-route metadata the composition root assembles at launch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderBundle {
    /// Route-specific feature flags beside the catalog.
    pub capabilities: RouteCapabilities,
    /// How this route authenticates to its upstream.
    pub auth_strategy: Option<AuthStrategy>,
    /// Automatic permission reviewer wired for this route, when any.
    pub permission_reviewer: Option<PermissionReviewerProvider>,
}

impl ProviderBundle {
    /// Creates one empty route bundle.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            capabilities: RouteCapabilities {
                trogonai_search: false,
                vision_fallback: false,
            },
            auth_strategy: None,
            permission_reviewer: None,
        }
    }
}

/// The native provider routes the interactive application may offer.
#[derive(Debug, Clone)]
pub struct ProviderSet<'a> {
    gateway: ProviderBundle,
    codex: ProviderBundle,
    grok: ProviderBundle,
    definitions: Option<&'a ConfiguredProviderRegistry>,
    configured_fn: Option<ConfiguredBundleFn>,
}

impl ProviderSet<'static> {
    /// Builds a gateway-only table for hosted sessions.
    #[must_use]
    pub fn gateway_only(gateway: ProviderBundle) -> Self {
        Self {
            gateway,
            codex: ProviderBundle::new(),
            grok: ProviderBundle::new(),
            definitions: None,
            configured_fn: None,
        }
    }

    /// Builds the native provider table with the configured-provider factory wired.
    #[must_use]
    pub fn native(gateway: ProviderBundle, codex: ProviderBundle, grok: ProviderBundle) -> Self {
        Self {
            gateway,
            codex,
            grok,
            definitions: None,
            configured_fn: Some(chat_completions::bundle),
        }
    }
}

impl<'a> ProviderSet<'a> {
    /// Selects one built-in route bundle.
    #[must_use]
    pub fn select(&self, provider: ProviderId) -> &ProviderBundle {
        match provider {
            ProviderId::Gateway => &self.gateway,
            ProviderId::Codex => &self.codex,
            ProviderId::Grok => &self.grok,
            ProviderId::Configured(_) => {
                static EMPTY: ProviderBundle = ProviderBundle::new();
                &EMPTY
            }
        }
    }

    /// Selects one configured provider bundle when definitions and a factory are wired.
    #[must_use]
    pub fn select_configured(&self, provider: ProviderId) -> Option<ConfiguredProviderBundle> {
        let configured_fn = self.configured_fn?;
        let definitions = self.definitions?;
        let bound = provider.bind(definitions).ok()?;
        let definition = definitions.get(bound.label())?;
        Some(configured_fn(&spec_from_definition(definition)))
    }

    /// Attaches configured-provider definitions loaded from settings.
    #[must_use]
    pub fn with_definitions(mut self, definitions: &'a ConfiguredProviderRegistry) -> Self {
        self.definitions = Some(definitions);
        self
    }
}

/// Application surface that owns one assembled [`ProviderSet`].
pub trait HasProviderSet {
    /// Returns the assembled provider route table.
    fn provider_set(&self) -> &ProviderSet<'_>;
}

/// Returns the permission reviewer selected by the active provider route.
#[must_use]
pub fn permission_reviewer_provider(
    app: &impl HasProviderSet,
    provider: ProviderId,
) -> Option<PermissionReviewerProvider> {
    app.provider_set().select(provider).permission_reviewer
}

/// Mirrors one settings definition into the gateway-facing configured spec.
#[must_use]
pub fn spec_from_definition(definition: &Definition) -> ConfiguredProviderSpec {
    definition.provider_spec()
}

#[cfg(test)]
mod tests;
