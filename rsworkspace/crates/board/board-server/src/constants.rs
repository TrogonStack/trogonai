pub(super) const LIVE_RUN_DETAILS: &str = "BOARD_LIVE_RUN_DETAILS";
pub(super) const SUPERVISION_WRITES: &str = "BOARD_SUPERVISION_WRITES";
pub(super) const VERCEL_WAKE_API_TOKEN: &str = "BOARD_VERCEL_WAKE_API_TOKEN";
pub(super) const VERCEL_WAKE_PROJECTS: &str = "BOARD_VERCEL_WAKE_PROJECTS";
pub(super) const BOARD_STORE_PEERS: &str = "BOARD_STORE_PEERS";
pub(super) const OIDC_ACCEPTED_AUDIENCES: &str = "BOARD_OIDC_ACCEPTED_AUDIENCES";
pub(super) const OIDC_CA_FILE: &str = "BOARD_OIDC_CA_FILE";
pub(super) const SPICEDB_CA_FILE: &str = "BOARD_SPICEDB_CA_FILE";

pub(super) const TRANSFER_RECOVERY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
pub(super) const TRANSFER_RECOVERY_MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(10);

pub(super) const TASK_CLAIM_RETENTION_SECS: &str = "BOARD_TASK_CLAIM_RETENTION_SECS";
pub(super) const TASK_CLAIM_RETENTION_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);

/// How long a scheduler that could not start waits before it tries again.
pub(super) const SCHEDULER_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(1);
