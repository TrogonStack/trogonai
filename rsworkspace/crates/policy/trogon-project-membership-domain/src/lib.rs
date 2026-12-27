//! Project membership decider (ADR#0066, ADR#0120): who holds which role on a
//! project. One stream per project; the stream is the boundary that keeps the
//! "never revoke the last administrator" rule race free.
//!
//! Authorization of the caller's identity is the service layer's job. What this
//! crate decides is the rule that needs state: only a current administrator
//! grants or revokes, and a project always keeps one administrator.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod bucket;
mod commands;
mod ids;
mod role;
mod state;

pub use bucket::{PROJECT_MEMBERSHIP_BUCKET, hex_token, membership_key, membership_key_for};
pub use commands::{
    EstablishProjectMembership, EstablishProjectMembershipError, GrantProjectRole, GrantProjectRoleError,
    RevokeProjectRole, RevokeProjectRoleError,
};
pub use ids::{IdError, PrincipalId, ProjectId};
pub use role::{ProjectRole, RoleError};
pub use state::{EvolveError, ProjectMembershipStateView};

/// The reason space project membership owns, as `ErrorInfo.domain` next to each
/// error's `reason_code()`. The proto package of the events.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "the public error domain is part of this crate's API contract"
    )
)]
pub const PROJECT_MEMBERSHIP_ERROR_DOMAIN: &str = "trogonai.policy.project_memberships.v1alpha1";

#[cfg(test)]
mod tests;
