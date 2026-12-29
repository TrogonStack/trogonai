use std::num::NonZeroU64;

/// Maximum durable events: request, decision, then one consume or withdraw.
pub const TOOL_PERMISSION_HISTORY_LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(2);

/// Upper bound on request lifetime from the host clock, in milliseconds.
pub const TOOL_PERMISSION_MAX_LIFETIME_MS: u64 = 300_000;

/// Inclusive upper bound for opaque Actor and call identifiers.
pub(super) const TOOL_PERMISSION_MAX_OPAQUE_ID_LEN: usize = 1024;

/// Inclusive upper bound for tenant, project and team selectors.
pub(super) const TOOL_PERMISSION_MAX_SCOPE_ID_LEN: usize = 128;

pub(super) const REQUESTED: &str = "trogonai.teams.tool_permission.v1alpha1.ToolPermissionRequested";
pub(super) const DECIDED: &str = "trogonai.teams.tool_permission.v1alpha1.ToolPermissionDecided";
pub(super) const WITHDRAWN: &str = "trogonai.teams.tool_permission.v1alpha1.ToolPermissionWithdrawn";
pub(super) const CONSUMED: &str = "trogonai.teams.tool_permission.v1alpha1.ToolPermissionConsumed";
