pub(crate) const SERVICE: &str = "TeamService";

use std::time::Duration;
pub(crate) const HEARTBEAT: Duration = Duration::from_secs(3);
pub(crate) const POLL: Duration = Duration::from_secs(1);
pub(crate) const TURN_TIMEOUT: Duration = Duration::from_secs(120);
