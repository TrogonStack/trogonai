use std::num::NonZeroU64;

/// Maximum durable events for one role-policy stream. Writes that would exceed it fail.
/// Grant and reduce reserve space so a live grant can still be revoked and the ceiling closed.
pub const ROLE_POLICY_HISTORY_LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(16_383);

/// Slots reserved after a grant or reduce so the live grant can still be revoked and the ceiling closed.
pub(super) const ROLE_POLICY_GRANT_MUTATION_RESERVE: u64 = 2;

/// Slot reserved after grant revocation so the issuer can still close the ceiling.
pub(super) const ROLE_POLICY_GRANT_REVOKE_RESERVE: u64 = 1;

pub(super) const CEILING_PUBLISHED: &str = "trogonai.teams.role_policy.v1alpha1.RoleCeilingPublished";
pub(super) const ROLE_GRANTED: &str = "trogonai.teams.role_policy.v1alpha1.OperatorRoleGranted";
pub(super) const ROLE_REDUCED: &str = "trogonai.teams.role_policy.v1alpha1.OperatorRoleReduced";
pub(super) const ROLE_REVOKED: &str = "trogonai.teams.role_policy.v1alpha1.OperatorRoleRevoked";
pub(super) const CEILING_REVOKED: &str = "trogonai.teams.role_policy.v1alpha1.RoleCeilingRevoked";
