/// How often `executeModelInspection`'s wait loop polls for a change nothing
/// woke it for.
///
/// Read by [`Runtime::execute_model_inspection`]'s wait loop.
pub(crate) const INSPECT_WAIT_EXTERNAL_POLL_MS: i64 = 100;

/// The home every harnessed store is rooted under.
#[cfg(test)]
pub const HOME: &str = "/home/ada";

/// The workspace every harnessed session names.
#[cfg(test)]
pub const PROJECT: &str = "/projects/trogonai";

/// The outcome a continuation whose record disagrees with the host is settled under.
pub(crate) const IDENTITY_MISMATCH: &str = "identity_mismatch";

/// The outcome a continuation whose operation name is unusable is settled under.
pub(crate) const INVALID_OPERATION_IDENTITY: &str = "invalid_operation_identity";

/// The outcome a continuation whose issuance has been withdrawn is settled under.
pub(crate) const OPERATION_IDENTITY_RETIRED: &str = "operation_identity_retired";

/// The outcome a continuation the manager applied but did not spend is handed back under.
pub(crate) const APPROVAL_NOT_CONSUMED: &str = "approval_not_consumed";

/// The scope every trace line from this file is filed under.
pub(crate) const TRACE_SCOPE: &str = "subagent";

/// The turn-history bound the managed driver builds each [`TurnContext`]
/// with, matching `owner::run`'s `MAX_HISTORY_TURNS`.
pub(crate) const MAX_HISTORY_TURNS: usize = 8;

/// How much of an identifier a trace line carries.
pub(crate) const TRACE_ID_BYTES: usize = 64;
