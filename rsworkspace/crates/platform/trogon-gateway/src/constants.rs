use std::time::Duration;

use trogon_std::NonZeroDuration;

use crate::supervision::RestartBackoff;

pub const NATS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const NATS_SERVER_INFO_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Grace window added to the longest configured stream retention when sizing the
/// claim-check bucket TTL, so a message at the edge of expiry can still resolve
/// its claim before the object is reclaimed.
pub const CLAIM_CHECK_TTL_GRACE: NonZeroDuration = NonZeroDuration::from_secs_const(24 * 60 * 60);

pub const DEFAULT_STREAM_MAX_AGE_SECS: u64 = 604_800;
pub const DEFAULT_NATS_ACK_TIMEOUT_SECS: u64 = 10;
pub const DEFAULT_GITLAB_TIMESTAMP_TOLERANCE_SECS: u64 = 300;
pub const DEFAULT_SLACK_TIMESTAMP_MAX_DRIFT_SECS: u64 = 300;
pub const DEFAULT_LINEAR_TIMESTAMP_TOLERANCE_SECS: u64 = 60;
pub const DEFAULT_INCIDENTIO_TIMESTAMP_TOLERANCE_SECS: u64 = 300;
pub const DEFAULT_ZOOM_TIMESTAMP_TOLERANCE_SECS: u64 = 300;
pub const DEFAULT_PLAID_TIMESTAMP_TOLERANCE_SECS: u64 = 300;
/// Enroute's documented maximum distance between a hook's `created` timestamp and the verifier's clock.
pub const DEFAULT_ENROUTE_TIMESTAMP_TOLERANCE_SECS: u64 = 300;
/// LiveKit's own `tokenLeeway`, applied to the `exp` and `nbf` of the webhook token.
pub const DEFAULT_LIVEKIT_TOKEN_LEEWAY_SECS: u64 = 60;

pub const SENTRY_MAX_ACK_TIMEOUT_SECS: u64 = 1;

pub const SLACK_RESTART_BACKOFF: RestartBackoff = RestartBackoff::new(Duration::from_secs(1), Duration::from_secs(30));

pub const METER_NAME: &str = "trogonai-gateway";

pub const CREDENTIAL_MANAGEMENT_ADMIN_TOKEN: &str = "TROGON_GATEWAY_CREDENTIAL_MANAGEMENT_ADMIN_TOKEN";
pub const OPENBAO_ADDR: &str = "OPENBAO_ADDR";
pub const OPENBAO_TOKEN: &str = "OPENBAO_TOKEN";
pub const OPENBAO_ALLOW_PLAINTEXT: &str = "OPENBAO_ALLOW_PLAINTEXT";
pub const CREDENTIAL_WORKER_INTERVAL: Duration = Duration::from_secs(30);
pub const CREDENTIAL_RUNTIME_PROJECTION_WORKER_INTERVAL: Duration = Duration::from_secs(30);

pub const ENABLE_RUNTIME_DISCORD_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_DISCORD_CREDENTIALS";
pub const ENABLE_RUNTIME_GITHUB_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_GITHUB_CREDENTIALS";
pub const ENABLE_RUNTIME_GITLAB_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_GITLAB_CREDENTIALS";
pub const ENABLE_RUNTIME_INCIDENTIO_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_INCIDENTIO_CREDENTIALS";
pub const ENABLE_RUNTIME_LINEAR_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_LINEAR_CREDENTIALS";
pub const ENABLE_RUNTIME_MICROSOFT_GRAPH_CREDENTIALS: &str =
    "TROGON_GATEWAY_ENABLE_RUNTIME_MICROSOFT_GRAPH_CREDENTIALS";
pub const ENABLE_RUNTIME_NOTION_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_NOTION_CREDENTIALS";
pub const ENABLE_RUNTIME_PLAID_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_PLAID_CREDENTIALS";
pub const ENABLE_RUNTIME_SENTRY_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_SENTRY_CREDENTIALS";
pub const ENABLE_RUNTIME_SLACK_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_SLACK_CREDENTIALS";
pub const ENABLE_RUNTIME_TELEGRAM_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_TELEGRAM_CREDENTIALS";
pub const ENABLE_RUNTIME_TWITTER_CREDENTIALS: &str = "TROGON_GATEWAY_ENABLE_RUNTIME_TWITTER_CREDENTIALS";

pub const DISCORD_BOT_TOKEN_RETRY_BACKOFF: RestartBackoff =
    RestartBackoff::new(Duration::from_secs(1), Duration::from_secs(30));
