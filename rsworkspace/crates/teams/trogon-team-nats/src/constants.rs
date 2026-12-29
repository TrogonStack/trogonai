pub(crate) const RESOURCE_HIERARCHY: &str = "RESOURCE_HIERARCHY";
pub(crate) const TEAM_SESSIONS: &str = "TEAM_SESSIONS";
pub(crate) const TEAM_SESSION_ASSIGNMENTS: &str = "TEAM_SESSION_ASSIGNMENTS";
pub(crate) const TEAM_ROLE_ASSIGNMENTS: &str = "TEAM_ROLE_ASSIGNMENTS";
pub(crate) const TEAM_PRIVATE_OFFER_POLICIES: &str = "TEAM_PRIVATE_OFFER_POLICIES";
pub(crate) const VALUE_LIMIT: usize = 4096;

/// Protected KV bucket holding independent Session input grants.
pub(crate) const TEAM_INPUT_GRANTS: &str = "TEAM_INPUT_GRANTS";

/// Protected KV bucket holding independent human tool-decision grants.
pub(crate) const TEAM_TOOL_GRANTS: &str = "TEAM_TOOL_GRANTS";

/// Protected KV bucket holding independent Team Work admission limits.
pub(crate) const TEAM_WORK_LIMITS: &str = "TEAM_WORK_LIMITS";

pub(crate) const INPUT_GRANT_VERSION: u64 = 1;
pub(crate) const TOOL_GRANT_VERSION: u64 = 1;
pub(crate) const WORK_LIMIT_VERSION: u64 = 1;
pub(crate) const WORK_LIMIT_VERSION_V2: u64 = 2;
pub(crate) const WORK_LIMIT_VERSION_V3: u64 = 3;

/// Split Session assignment: a separate Session owner may acquire teardown rights.
pub(crate) const SESSION_ASSIGNMENT_SPLIT_VERSION: u64 = 1;
/// Exclusive Session assignment: older readers reject this version instead of
/// letting a separate Session owner acquire teardown rights.
pub(crate) const SESSION_ASSIGNMENT_EXCLUSIVE_VERSION: u64 = 2;

pub(crate) const PURPOSE_REVIEW_FOCUS: &str = "review_focus";
pub(crate) const PURPOSE_TOOL_DECISION: &str = "tool_decision";

/// An exclusive claim on independently issued inventory. A legacy publisher
/// must never confirm this record and obtain its revocation receipt.
pub(crate) const CLAIMED_BINDING_VERSION: u64 = 3;

/// Protected KV bucket holding independent ACP Session owner inventory.
pub(crate) const TEAM_ACP_SESSIONS: &str = "TEAM_ACP_SESSIONS";

pub(crate) const ACP_SESSION_VERSION: u64 = 1;

/// Protected KV bucket holding collaboration_ref → Team mappings.
pub(crate) const TEAM_DIRECTORY: &str = "TEAM_DIRECTORY";

pub(crate) const DIRECTORY_VERSION: u64 = 1;

/// Immutable records issued by the trusted tool execution owner.
pub(crate) const TEAM_TOOL_OPERATIONS: &str = "TEAM_TOOL_OPERATIONS";
pub(crate) const TOOL_OPERATION_VERSION: u64 = 1;
pub(crate) const OPERATION_ID_DOMAIN: &[u8] = b"trogonai.team-tool-operation.v1";

pub(crate) const TOOL_PERMISSION_ACTOR: &str = "command-actor";
