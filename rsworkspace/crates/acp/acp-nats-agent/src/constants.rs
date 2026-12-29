use std::time::Duration;

/// NATS subject length limit used when building agent connection grants.
pub const MAX_SUBJECT_BYTES: usize = 256;

pub const DEFAULT_OPERATION_TIMEOUT: Duration = Duration::from_secs(30);
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Subject tail of the bridge's `session.ready` signal,
/// `{prefix}.v1.session.{id}.agent.ext.ready` (see `acp_nats::ExtReadySubject`).
pub const SESSION_READY_SUFFIX: &str = ".agent.ext.ready";

/// How long to keep retrying to recreate a lost consumer. Tied to
/// [`COMMANDS_ACK_WAIT`](acp_nats::jetstream::consumers::COMMANDS_ACK_WAIT): past it, JetStream has redelivered every command this
/// host held, so staying up buys nothing over a restart.
pub const RESUBSCRIBE_DEADLINE: Duration = acp_nats::jetstream::consumers::COMMANDS_ACK_WAIT;
pub const RESUBSCRIBE_MIN_DELAY: Duration = Duration::from_millis(250);
pub const RESUBSCRIBE_MAX_DELAY: Duration = Duration::from_secs(10);

/// How often a host checks whether the commands it settled are deleted from
/// COMMANDS, so it can stop tracking them.
pub const SETTLED_RECHECK_INTERVAL: Duration = Duration::from_secs(10);
