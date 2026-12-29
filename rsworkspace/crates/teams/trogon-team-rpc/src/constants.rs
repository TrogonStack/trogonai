pub(crate) const SERVICE: &str = "TeamService";

use std::time::Duration;
pub(crate) const HEARTBEAT: Duration = Duration::from_secs(3);
pub(crate) const POST_TO_CHANNEL: &str = "post_to_channel";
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

/// Authenticated Agent session tool-permission RPCs share the Peer subject grammar.
/// DecideSessionToolPermission is never registered or granted to workers.
pub const TEAM_TOOL_PERMISSION_SERVICE_NAME: &str = "TeamToolPermissionService";
pub const TEAM_TOOL_PERMISSION_AGENT_METHODS: [&str; 4] = [
    "RequestSessionToolPermission",
    "GetSessionToolPermission",
    "ConsumeSessionToolPermission",
    "WithdrawSessionToolPermission",
];

/// Hosted Console signed-person methods. Workers never receive Decide here.
pub const TEAM_TOOL_PERMISSION_PERSON_METHODS: [&str; 2] = ["GetSessionToolPermission", "DecideSessionToolPermission"];

/// One scan bounds contention retries per worker invocation.
pub(crate) const MAX_CLAIM_ATTEMPTS: usize = 8;

/// One pass can traverse all 4,096 retained tasks, with at most 128 offers per page.
pub(crate) const WORK_PAGE_SIZE: u32 = 128;
pub(crate) const WORK_PAGE_LIMIT: usize = 32;

/// NATS subject length limit used when building client connection grants.
pub(crate) const MAX_SUBJECT_BYTES: usize = 256;

/// Fixed non-model reply when the person declined or the request expired.
pub(crate) const NO_REVIEW_REPLY: &str = "No review ran because the signed review choice was declined or expired.";

pub(crate) const REVIEW_POLL: Duration = Duration::from_secs(1);
/// Local bound for waiting on a signed choice. Host `expires_at_ms` can end sooner.
pub(crate) const REVIEW_WAIT: Duration = Duration::from_secs(35);

// At page size one a full host may need a final empty page.
pub(crate) const ROSTER_PAGE_BOUND: usize = 128;
