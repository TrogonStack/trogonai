//! What a turn actually runs on, once a child's own overrides are weighed
//! against the session's durable defaults.

use trogonai_harness_session::durable_state::DurableSessionPreferences;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::ReasoningEffort;

use crate::configuration::Configuration;

/// The model and reasoning effort one turn actually runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnPreferences {
    /// The model the turn runs on.
    pub model: ModelId,
    /// How hard that model is asked to think.
    pub effort: ReasoningEffort,
    /// The premium latency preference inherited from the parent session.
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierPreference,
}

/// Resolves what a turn runs on: the child's own configuration where it says
/// something, the session's durable preferences everywhere else.
#[must_use]
pub fn resolve_turn_preferences(
    configuration: &Configuration,
    persisted: &DurableSessionPreferences,
) -> TurnPreferences {
    TurnPreferences {
        service_tier: persisted.service_tier,
        model: configuration.model.clone().unwrap_or_else(|| persisted.model.clone()),
        effort: configuration.effort.clone().unwrap_or_else(|| persisted.effort.clone()),
    }
}

#[cfg(test)]
mod tests;
