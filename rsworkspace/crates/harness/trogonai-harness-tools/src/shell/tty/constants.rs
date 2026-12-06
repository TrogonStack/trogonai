use super::ExecuteTerminalError;
use std::time::Duration;

pub(super) const TRACE_SCOPE: &str = "shell";

pub(super) const TIMEOUT_EXPIRED: &str = "TimeoutExpired";

pub(super) const CONTROL_SETTLEMENT_BUDGET: Duration = Duration::from_secs(5);

pub(super) const AUTHORITY_UNAVAILABLE: ExecuteTerminalError = ExecuteTerminalError::AUTHORITY_UNAVAILABLE;

pub(super) const INVALID_REQUEST: ExecuteTerminalError = ExecuteTerminalError::INVALID_REQUEST;
