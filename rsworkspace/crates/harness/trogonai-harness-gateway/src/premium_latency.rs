//! Admission for the documented OpenAI Gateway premium latency lane.

use trogonai_harness_types::service_tier::{PremiumLatencyCapability, ServiceTierPreference};
use trogonai_harness_types::{ProviderId, ProviderRouting};

/// Why an explicit paid latency request cannot be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PremiumLatencyError {
    /// This route does not implement the upstream Gateway lane.
    #[error("Ultrafast requires the OpenAI Gateway route")]
    Provider,
    /// Official documentation does not establish this model's availability.
    #[error("Ultrafast is not documented for this model")]
    Model,
    /// No live catalog capability establishes support.
    #[error("Ultrafast requires a verified compatible Gateway model catalog")]
    Catalog,
    /// A hard routing restriction excludes OpenAI.
    #[error("Ultrafast requires routing that permits openai")]
    Routing,
}

/// Rejects unsupported combinations before provider delivery.
pub fn admit(
    preference: ServiceTierPreference,
    provider: ProviderId,
    model: &str,
    capability: PremiumLatencyCapability,
    routing: &ProviderRouting,
) -> Result<(), PremiumLatencyError> {
    if !preference.enabled() {
        return Ok(());
    }
    if provider != ProviderId::Gateway {
        return Err(PremiumLatencyError::Provider);
    }
    if !matches!(model, "openai/gpt-6-astra" | "openai/gpt-6.1-sol") {
        return Err(PremiumLatencyError::Model);
    }
    if capability != PremiumLatencyCapability::Ultrafast {
        return Err(PremiumLatencyError::Catalog);
    }
    if routing.strict()
        && !routing.order().slugs().is_empty()
        && !routing.order().slugs().iter().any(|slug| slug.as_str() == "openai")
    {
        return Err(PremiumLatencyError::Routing);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
