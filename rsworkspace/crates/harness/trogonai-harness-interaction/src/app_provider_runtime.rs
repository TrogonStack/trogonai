//! Application-owned provider and model selection state.
//!
//! Holds the active provider route and model slug, with a no-fail publication boundary once
//! fallible preparation finishes.

use std::sync::Arc;

use trogonai_harness_host::GatewayHttpPool;
use trogonai_harness_types::{ProviderId, ProviderSelection};

/// Active provider route and model slug owned by the application.
#[derive(Debug, Clone)]
pub struct Runtime {
    active_provider: ProviderId,
    model: String,
    /// Process-long pooled HTTP client for gateway chat traffic.
    gateway_http_pool: Option<Arc<dyn GatewayHttpPool>>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

/// A provider route paired with a borrowed model slug.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorrowedSelection<'a> {
    /// The provider the model is reached through.
    pub provider: ProviderId,
    /// The model selected on that provider.
    pub model: &'a str,
}

impl Runtime {
    /// Creates an idle runtime defaulting to the gateway route.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active_provider: ProviderId::Gateway,
            model: String::new(),
            gateway_http_pool: None,
        }
    }

    /// Returns the current selection.
    ///
    /// The model slice is borrowed until the next mutation.
    #[must_use]
    pub fn selection(&self) -> BorrowedSelection<'_> {
        BorrowedSelection {
            provider: self.active_provider,
            model: &self.model,
        }
    }

    /// Returns the gateway HTTP pool when one has been installed.
    #[must_use]
    pub fn gateway_http_pool(&self) -> Option<&Arc<dyn GatewayHttpPool>> {
        self.gateway_http_pool.as_ref()
    }

    /// Creates the gateway pool once.
    ///
    /// Allocation failure leaves the pool absent rather than failing the caller.
    /// The native host supplies the concrete pool through `create`.
    pub fn ensure_gateway_http_pool<F>(&mut self, create: F)
    where
        F: FnOnce() -> Option<Arc<dyn GatewayHttpPool>>,
    {
        if self.gateway_http_pool.is_none() {
            self.gateway_http_pool = create();
        }
    }

    /// Replaces the model on the active provider.
    pub fn replace_model(&mut self, value: &str) {
        self.adopt_owned(self.active_provider, value);
    }

    /// Replaces both the provider route and model slug.
    pub fn replace_selection(&mut self, provider: ProviderId, value: &str) {
        self.adopt_owned(provider, value);
    }

    /// Transfers `model` into the runtime.
    ///
    /// All fallible preparation must finish before this no-fail publication
    /// boundary.
    pub fn adopt_owned(&mut self, provider: ProviderId, model: impl Into<String>) {
        self.model = model.into();
        self.active_provider = provider;
    }
}

/// Application surface that owns [`Runtime`].
pub trait HasProviderSelection {
    /// Returns the owned provider selection runtime.
    fn provider_selection(&self) -> &Runtime;
    /// Returns the owned provider selection runtime mutably.
    fn provider_selection_mut(&mut self) -> &mut Runtime;
}

/// Returns the application's selected model slug.
#[must_use]
pub fn model(app: &impl HasProviderSelection) -> &str {
    app.provider_selection().selection().model
}

/// Returns the application's selected provider route.
#[must_use]
pub fn provider(app: &impl HasProviderSelection) -> ProviderId {
    app.provider_selection().selection().provider
}

/// Replaces the application's selected model on the active provider.
pub fn replace_model(app: &mut impl HasProviderSelection, value: &str) {
    app.provider_selection_mut().replace_model(value);
}

/// Replaces the application's provider route and model slug.
pub fn replace_selection(app: &mut impl HasProviderSelection, selected_provider: ProviderId, value: &str) {
    app.provider_selection_mut().replace_selection(selected_provider, value);
}

/// Converts a borrowed runtime selection into the typed wire shape when valid.
pub fn validated_selection(
    selection: BorrowedSelection<'_>,
) -> Result<ProviderSelection, trogonai_harness_types::IdError> {
    Ok(ProviderSelection {
        provider: selection.provider,
        model: trogonai_harness_types::ModelId::new(selection.model)?,
    })
}

#[cfg(test)]
mod tests;
