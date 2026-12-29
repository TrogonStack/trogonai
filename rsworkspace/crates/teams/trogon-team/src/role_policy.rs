//! Time-bounded operator role-delegation ceilings and safe grants.
//!
//! An independent policy issuer publishes the ceiling for one exact Agent
//! revision. A distinct operator may grant, reduce and revoke only within that
//! ceiling. The trusted host supplies clock and identity evidence; this module
//! never looks them up. Typed events are the audit facts for each decision.

mod codec;
mod constants;
mod domain;
mod error;
mod events;
mod evolve;
mod grant;
mod publish_ceiling;
mod reduce;
mod revoke;
mod state;

pub use constants::ROLE_POLICY_HISTORY_LIMIT;
pub use domain::{OperatorId, OperatorRoleGrant, PolicyIssuerId, RoleCeiling, RolePolicyScope, RolePolicyStreamId};
pub use error::RolePolicyError;
pub use events::{
    OperatorRoleGranted, OperatorRoleReduced, OperatorRoleRevoked, RoleCeilingPublished, RoleCeilingRevoked,
    RolePolicyActor, RolePolicyEvent,
};
pub use grant::{GrantOperatorRole, GrantOperatorRoleParams};
pub use publish_ceiling::{PublishRoleCeiling, PublishRoleCeilingParams};
pub use reduce::{ReduceOperatorRole, ReduceOperatorRoleParams};
pub use revoke::{RevokeOperatorRole, RevokeOperatorRoleParams, RevokeRoleCeiling, RevokeRoleCeilingParams};
pub use state::{RolePolicyPhase, RolePolicySnapshot, RolePolicyState};

pub use crate::work::{Budget, CapabilityId, RoleId, UnixMillis};
