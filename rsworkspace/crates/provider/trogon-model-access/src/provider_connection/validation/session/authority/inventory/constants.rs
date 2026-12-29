use std::time::Duration;

pub const APPROVAL_STREAM: &str = "PROVIDER_ATTEMPT_APPROVALS";
pub(super) const APPROVAL_FILTER_SUFFIX: &str = ".model-access.approvals.*.*";
pub(super) const REFRESH_INTERVAL: Duration = Duration::from_millis(250);
pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Bound for the first exact turn approval when the subject is still empty.
#[cfg(any(test, feature = "team-sessions"))]
pub(super) const WAIT_FOR_TURN: Duration = Duration::from_secs(5);
pub(super) const LAUNCH_DOMAIN: &[u8] = b"trogonai.ready-launch.v1\0";
pub(super) const PRIMARY_DOMAIN: &[u8] = b"trogonai.primary-access.v1\0";
pub(super) const SOURCE_DOMAIN: &[u8] = b"trogonai.source-access.v1\0";
pub(super) const TURN_DOMAIN: &[u8] = b"trogonai.turn-access.v1\0";
pub(super) const START_COMMAND_DOMAIN: &[u8] = b"trogonai.start-execution.v1\0";
pub(super) const END_COMMAND_DOMAIN: &[u8] = b"trogonai.end-execution.v1\0";
pub(super) const RECOVERED_EXIT_DOMAIN: &[u8] = b"trogonai.recovered-exit.v1\0";
pub(super) const START_PHASE: &str = "start";
pub(super) const END_PHASE: &str = "end";
