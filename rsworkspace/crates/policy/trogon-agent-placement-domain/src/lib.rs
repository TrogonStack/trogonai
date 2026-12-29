//! Agent placement decider (ADR#0025, ADR#0066): current Project affiliation of
//! an Agent inside a tenant. One stream per tenant+Agent; Project lifecycle and
//! Node tree operations stay elsewhere. Genesis `parent` fields are never
//! evidence of current placement. No Team mutation APIs and no I/O live here.
//!
//! Adapters should call [`PlaceAgent::decide_placement`], [`MoveAgent::decide_placement`],
//! and [`RemoveAgent::decide_placement`]. Those return [`PlacementDecision::Confirm`]
//! when StreamUnchanged concurrency should succeed without appending (same-
//! destination move; already-missing remove). [`Decider::decide`] maps confirm to
//! a typed error with [`MoveAgentError::is_confirm`] / [`RemoveAgentError::is_confirm`].
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod commands;
mod ids;
mod state;

pub use commands::{
    MoveAgent, MoveAgentError, PlaceAgent, PlaceAgentError, PlacementDecision, RemoveAgent, RemoveAgentError,
};
pub use ids::{AgentId, IdError, PlacementStreamId, ProjectId, TenantId};
pub use state::{AgentPlacementStateView, EvolveError};

/// The reason space agent placement owns, as `ErrorInfo.domain` next to each
/// error's `reason_code()`. Matches the faults package domain stem.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "the public error domain is part of this crate's API contract"
    )
)]
pub const AGENT_PLACEMENT_ERROR_DOMAIN: &str = "hierarchy.agent_placements";

#[cfg(test)]
mod tests;
