pub(crate) const SERVICE: &str = "TeamService";

use std::time::Duration;
pub(crate) const HEARTBEAT: Duration = Duration::from_secs(3);
pub(crate) const POLL: Duration = Duration::from_secs(1);
pub(crate) const TURN_TIMEOUT: Duration = Duration::from_secs(120);

/// Authenticated Agent channel RPCs share the Peer subject grammar.
pub const TEAM_CHANNEL_SERVICE_NAME: &str = "TeamChannelService";
pub const TEAM_CHANNEL_AGENT_METHODS: [&str; 6] = [
    "JoinChannel",
    "LeaveChannel",
    "PostToChannel",
    "AdvanceReaderCursor",
    "ReadChannel",
    "ListChannels",
];

/// Authenticated Agent work RPCs share the Peer subject grammar.
pub const TEAM_WORK_SERVICE_NAME: &str = "TeamWorkService";
pub const TEAM_WORK_AGENT_METHODS: [&str; 6] = [
    "ListEligibleWork",
    "GetWork",
    "ClaimWork",
    "ClaimPrivateWork",
    "RenewWork",
    "CompleteWork",
];

/// Authenticated Agent job RPCs share the Peer subject grammar.
pub const TEAM_JOB_SERVICE_NAME: &str = "TeamJobService";
pub const TEAM_JOB_AGENT_METHODS: [&str; 3] = ["GetJob", "SubmitReview", "SubmitStepResult"];

/// Authenticated Agent session-input RPCs share the Peer subject grammar.
/// AnswerSessionInput is never registered or granted to workers.
pub const TEAM_INPUT_SERVICE_NAME: &str = "TeamInputService";
pub const TEAM_INPUT_AGENT_METHODS: [&str; 2] = ["RequestSessionInput", "GetSessionInput"];

/// Hosted Console signed-person methods. RequestSessionInput is never exposed here.
pub const TEAM_INPUT_PERSON_METHODS: [&str; 2] = ["GetSessionInput", "AnswerSessionInput"];

/// One scan bounds contention retries per worker invocation.
pub(crate) const MAX_CLAIM_ATTEMPTS: usize = 8;

/// One pass can traverse all 4,096 retained tasks, with at most 128 offers per page.
pub(crate) const WORK_PAGE_SIZE: u32 = 128;
pub(crate) const WORK_PAGE_LIMIT: usize = 32;
