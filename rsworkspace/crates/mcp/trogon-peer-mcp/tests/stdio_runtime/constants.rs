use std::time::Duration;

pub(crate) const MCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const MCP_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const BROKER_DENIAL_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const GRANT_SILENCE_TIMEOUT: Duration = Duration::from_millis(50);

pub(crate) const TEAM_PROJECT_ID: &str = "shop";
pub(crate) const TEAM_ID: &str = "checkout";
pub(crate) const FIXTURE_CHANNEL_ID: &str = "reviews";
pub(crate) const FIXTURE_CHANNEL_REVISION: u64 = 2;
pub(crate) const FIXTURE_TASK_ID: &str = "verify-retry";
pub(crate) const FIXTURE_ROLE_ID: &str = "reviewer";
pub(crate) const FIXTURE_OFFER_BUDGET: u64 = 3;
pub(crate) const FIXTURE_JOB_ID: &str = "checkout-verify";
pub(crate) const FIXTURE_JOB_REVISION: u64 = 2;
pub(crate) const FIXTURE_STEP_ID: &str = "implement";

pub(crate) const PEER_ONLY_TOOL_COUNT: usize = 6;
pub(crate) const CHANNEL_WORK_AND_JOB_TOOL_COUNT: usize = 20;

pub(crate) const TEAM_LIST_FIXTURE_DESCRIPTION: &str = "deterministic peer-mcp stdio team list fixture";
