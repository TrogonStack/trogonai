pub(crate) const SERVICE: &str = "TeamService";

use std::time::Duration;
pub(crate) const HEARTBEAT: Duration = Duration::from_secs(3);
pub(crate) const POLL: Duration = Duration::from_secs(1);
pub(crate) const TURN_TIMEOUT: Duration = Duration::from_secs(120);

/// Authenticated Agent channel RPCs share the Peer subject grammar.
pub const TEAM_CHANNEL_SERVICE_NAME: &str = "TeamChannelService";
pub const TEAM_CHANNEL_AGENT_METHODS: [&str; 5] = [
    "JoinChannel",
    "LeaveChannel",
    "PostToChannel",
    "AdvanceReaderCursor",
    "ReadChannel",
];
