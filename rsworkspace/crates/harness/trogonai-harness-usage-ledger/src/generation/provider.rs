//! The seam a session asks for the authoritative account of a generation.
//!
//! Cancellation leaves the request. A `*std.atomic.Value(bool)` in the input is
//! how a blocking callee learns the caller gave up; dropping the future is how
//! it learns here, and an implementor that observes a stop it cannot unwind from
//! reports [`LookupError::Cancelled`].

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_types::{ByProvider, Credential, GenerationId, ProviderId};

use crate::generation::lookup::LookupOutcome;
use crate::session::usage::TeamName;

/// Why a lookup produced no conclusion at all.
///
/// Distinct from [`LookupOutcome`], which is what the gateway concluded. These
/// two say the gateway was never asked, or never answered, so the caller learns
/// nothing about the generation and its pending state is untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LookupError {
    /// The caller asked to stop before an answer arrived.
    #[error("generation usage lookup was cancelled")]
    Cancelled,
    /// No provider is wired up, or the transport failed.
    #[error("generation usage lookup is unavailable")]
    Unavailable,
}

/// What one lookup needs to identify a generation to the gateway.
#[derive(Debug, Clone, Copy)]
pub struct LookupRequest<'a> {
    /// Credential for the account that ran the generation.
    pub credential: &'a Credential,
    /// Team the generation was billed to, when it was billed to one.
    ///
    /// It comes off the pending record the session wrote down rather than from
    /// however the runtime happens to be configured now, so it is the snapshot's
    /// [`TeamName`] and not a freshly configured identifier.
    pub team: Option<&'a TeamName>,
    /// Origin to ask.
    pub origin: &'a str,
    /// The generation to account for.
    pub generation: &'a GenerationId,
}

/// Whoever can ask the gateway what a generation actually cost.
#[async_trait]
pub trait GenerationUsageProvider: Send + Sync {
    /// Asks for the account of one generation.
    async fn lookup(&self, request: LookupRequest<'_>) -> Result<LookupOutcome, LookupError>;
}

/// A provider for a host with no way to ask.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoGenerationUsage;

#[async_trait]
impl GenerationUsageProvider for NoGenerationUsage {
    async fn lookup(&self, _request: LookupRequest<'_>) -> Result<LookupOutcome, LookupError> {
        Err(LookupError::Unavailable)
    }
}

/// Which route can be asked about a generation, when any can.
///
/// A generation was billed to the route that ran it, so asking a different route about it is
/// not a worse answer but a wrong one: a session holds one of these and asks only the route its
/// pending record names.
#[derive(Clone, Default)]
pub struct GenerationUsageRoutes(ByProvider<Option<Arc<dyn GenerationUsageProvider>>>);

impl GenerationUsageRoutes {
    /// One route per provider, each wired or not.
    #[must_use]
    pub fn new(routes: ByProvider<Option<Arc<dyn GenerationUsageProvider>>>) -> Self {
        Self(routes)
    }

    /// Only the default route can be asked.
    #[must_use]
    pub fn gateway_only(provider: Arc<dyn GenerationUsageProvider>) -> Self {
        Self(ByProvider::gateway_only(provider))
    }

    /// The provider for `provider`, when that route has one wired.
    #[must_use]
    pub fn select(&self, provider: ProviderId) -> Option<&dyn GenerationUsageProvider> {
        self.0.get(provider)?.as_deref()
    }
}

impl std::fmt::Debug for GenerationUsageRoutes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut listed = formatter.debug_struct("GenerationUsageRoutes");
        for (provider, wired) in self.0.iter() {
            listed.field(
                match provider {
                    ProviderId::Gateway => "gateway",
                    ProviderId::Codex => "codex",
                    ProviderId::Grok => "grok",
                    ProviderId::Configured(_) => "configured",
                },
                &wired.is_some(),
            );
        }
        listed.finish()
    }
}

#[cfg(test)]
mod tests;
