pub(super) const TRACE_SCOPE: &str = "core";

/// The status a command refused for a stale approval reports.
pub(super) const APPROVAL_RESET_STATUS: i64 = 126;

pub(super) const APPROVAL_RESET_MESSAGE: &str = "trogonai-agent did not run this command: the shell startup files changed after it was approved. Request it again to ask for approval.\n";
