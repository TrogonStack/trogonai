use std::time::Duration;

pub(super) const HEARTBEAT: Duration = Duration::from_secs(3);
pub(super) const POLL: Duration = Duration::from_secs(1);
// At page size one a full host may need a final empty page.
pub(super) const MAX_PEERS: usize = 128;
