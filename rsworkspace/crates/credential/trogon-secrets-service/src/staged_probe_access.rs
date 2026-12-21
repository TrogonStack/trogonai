//! Custody-side `ResolveForTrustedUse` for the identity probe only.
//!
//! The only authorization this route admits is the attempt-scoped
//! [`AttemptRef`] of ADR#0094 Decision 5 and ADR#0095 Decisions 5 and 12. The
//! registered probe worker is authenticated from the protected subject, its
//! xkey is pinned by the live probe-worker registry, and the request must name
//! the exact current attempt, stage version and durable audit correlation.
//! The staged access token is opened through KSM and sealed to that registered
//! xkey. No grant, MCP use, refresh, arbitrary `SecretRef` or caller-selected
//! xkey is accepted.
//!
//! The route is core NATS request/reply only. It subscribes with the literal
//! `service` principal kind and replies only to the caller's scoped inbox, so
//! no stream captures request or response bodies. Requests are bounded and
//! decoded through the strict protobuf preflight before any material read.

mod authority;
mod error;
mod material;
mod service;
mod stage;
mod transport;
mod wire;

#[cfg(test)]
mod tests;

pub use authority::{
    AccountIdentityStagedProbeAuthority, AdmittedStagedProbe, RegisteredStageCaller, StagedProbeAuthority,
    StagedProbeCaller,
};
pub use error::StagedProbeAccessError;
pub use material::{
    OpenedStagedProbe, StageWriteContextStagedProbe, StagedProbeContext, StagedProbeContextSource, StagedProbeMaterial,
    TokenSetStagedProbeMaterial,
};
pub use service::StagedProbeAccessService;
pub use stage::{StageStoreStagedProbeStage, StagedProbeStage, StagedProbeStageSource};
pub use transport::{RESOLVE_FOR_TRUSTED_USE_SUBSCRIPTION, StagedProbeServer, StagedProbeServerError};
pub use wire::{StagedProbeWire, StagedProbeWireError};

use std::time::Duration;

/// The staged bundle generation of ADR#0095 Decision 12. The staged envelope is
/// sealed at generation 1 and is never refreshed.
pub const STAGED_PROBE_BUNDLE_GENERATION: u64 = 1;
/// The staged KV version at the attempt's staging path.
pub const STAGED_PROBE_STORE_VERSION: u64 = 1;
/// Provider expiry skew used when the integrating service does not supply its
/// own [`ValidityPolicy`](crate::broker_material::ValidityPolicy).
pub const STAGED_PROBE_EXPIRY_SKEW: Duration = Duration::from_secs(30);
/// Largest strict-wire request accepted by the route.
pub const MAX_STAGED_PROBE_REQUEST_BYTES: usize = 16 * 1024;
/// Largest access token the route will seal into a reply.
pub const MAX_STAGED_ACCESS_TOKEN_BYTES: usize = 64 * 1024;
