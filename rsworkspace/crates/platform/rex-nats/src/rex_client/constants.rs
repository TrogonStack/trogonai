use std::time::Duration;

pub(super) const SUBPROTOCOL: &str = "rex.control.v1";
pub(super) const CONTROL_PATH: &str = "/api/control";
pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const MAX_REPLAY_EVENTS: usize = 4096;
pub(super) const MAX_BOOTSTRAP_BYTES: usize = 8 * 1024 * 1024;
pub(super) const CLIENT_DROPPED: &str = "Rex client dropped";
