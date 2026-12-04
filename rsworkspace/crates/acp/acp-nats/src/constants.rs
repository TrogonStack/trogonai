use std::time::Duration;

pub const ENV_ACP_PREFIX: &str = "ACP_PREFIX";
pub const DEFAULT_ACP_PREFIX: &str = "acp";

pub const ENV_OPERATION_TIMEOUT_SECS: &str = "ACP_OPERATION_TIMEOUT_SECS";
pub const ENV_PROMPT_TIMEOUT_SECS: &str = "ACP_PROMPT_TIMEOUT_SECS";
pub const ENV_CONNECT_TIMEOUT_SECS: &str = "ACP_NATS_CONNECT_TIMEOUT_SECS";

pub const DEFAULT_OPERATION_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_PROMPT_TIMEOUT: Duration = Duration::from_secs(7200);
pub const DEFAULT_MAX_CONCURRENT_CLIENT_TASKS: usize = 256;
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
pub const MIN_TIMEOUT_SECS: u64 = 1;

// TODO: replace with Duration::from_days(30) once duration_constructors is stable
pub const DEFAULT_STREAM_MAX_AGE: Duration = Duration::from_hours(30 * 24);
/// How long `CLIENT_OPS` keeps a stored notification. A reader that lost its
/// connection resumes after the last update it saw, so this bounds the outage
/// it can resume across, not how long anyone may look back.
pub const CLIENT_OPS_MAX_AGE: Duration = Duration::from_hours(1);
/// How long one try at storing a notification waits for the stream's
/// acknowledgement before sending it again. A stream acknowledges in
/// milliseconds; a try that gets nothing back was most likely lost with a
/// connection that dropped.
pub const STORE_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a finished prompt or other session command waits for the bridge to deliver
/// the session's stored updates before answering anyway. They are normally
/// delivered within milliseconds; this only bounds a feed that lost its place.
pub const UPDATE_CATCH_UP_TIMEOUT: Duration = Duration::from_secs(5);
pub const SESSION_READY_DELAY: Duration = Duration::from_millis(100);
pub const TEST_PROMPT_TIMEOUT: Duration = Duration::from_secs(5);

/// How far before the request a recreated response consumer starts reading.
///
/// The first consumer delivers only new messages, which is exact because it
/// exists before the request is published. A consumer recreated after a
/// failure cannot know which responses it missed, so it rereads the session's
/// responses from a wall-clock point before the request. The margin absorbs
/// clock skew between this host and the NATS server; replies to other requests
/// it rereads are skipped by `Jsonrpc-Id`.
pub const RESUME_REWIND: Duration = Duration::from_secs(60);
pub const RESUME_BACKOFF_MIN: Duration = Duration::from_millis(100);
pub const RESUME_BACKOFF_MAX: Duration = Duration::from_secs(2);

pub const AGENT_UNAVAILABLE: i32 = -32001;

pub const SESSION_PREFIX: &str = ".session.";
pub const SESSION_AGENT_MARKER: &str = ".agent.";
pub const SESSION_CLIENT_MARKER: &str = ".client.";
pub const EXT_SUBJECT_PREFIX: &str = "ext.";

pub const CONTENT_TYPE_JSON: &str = "application/json";
pub const CONTENT_TYPE_PLAIN: &str = "text/plain";

pub const SESSION_ID_HEADER: &str = "X-Session-Id";
pub const CAUSATION_ID_HEADER: &str = "X-Causation-Id";

/// Stream suffixes this crate used to provision and no longer does.
///
/// Dropping a variant from `AcpStream` stops the provisioner from creating the
/// stream, but a deployment that ran an earlier release still has it, still has
/// its stored messages, and still bills for its storage. Nothing here deletes
/// anything: a stream delete is unrecoverable, it races an operator who may still
/// be draining the old stream, and a rollback to the prior release would silently
/// re-create it empty. Retirement is an operator step, and this list is what names
/// the streams that step applies to.
///
/// See `docs/how-to/retire-acp-notifications-stream.md`.
pub const RETIRED_STREAM_SUFFIXES: [&str; 1] = ["NOTIFICATIONS"];

/// The header naming the client that sent a request: the `clientInfo.name`
/// from that client's last `initialize`. Absent when the client sent no
/// `clientInfo`, when the name cannot travel as a header value, and on
/// requests from older bridges.
pub const ACP_CLIENT_HEADER: &str = "X-Acp-Client";
