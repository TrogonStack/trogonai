//! Every constant in the server, in one place. The domain modules re-export
//! the ones they own (`protocol::`, `stream::`, `pipeline::` paths keep
//! working), but this file is the single definition site.

use std::time::Duration;

// ---- Protocol ----

pub const VERSION: &str = "2026-04-01";

/// Milliseconds for 9999-12-31T23:59:59.999Z, the ceiling for stored timestamps.
pub const MAX_TIMESTAMP_MS: i64 = 253_402_300_799_999;

/// One year in milliseconds, the ceiling for lease TTLs.
pub const MAX_TTL_MS: i64 = 31_536_000_000;

// ---- Tag names ----
// Serde `rename` attributes and `json!` envelope
// keys still need literals; everything else must reference these.

pub const TAG_TARGET: &str = "workflow:target";
pub const TAG_TIMER: &str = "workflow:timer";
pub const TAG_DELAY: &str = "workflow:delay";
pub const TAG_EXTERNAL: &str = "workflow:external";
pub const TAG_SCOPE: &str = "workflow:scope";
pub const TAG_ORIGIN: &str = "workflow:origin";
pub const TAG_BRANCH: &str = "workflow:branch";
pub const TAG_PARENT: &str = "workflow:parent";
pub const TAG_PREFIX: &str = "workflow:prefix";
pub const TAG_SCHEDULE: &str = "workflow:schedule";
pub const TAG_INVOKE: &str = "workflow:invoke";
/// Deployment version of the function that may run a run or child. It is
/// deliberately separate from `workflow:version`, which names in-workflow
/// branch markers.
pub const TAG_FN_VERSION: &str = "workflow:fn-version";
/// Where a settled root's archived journal is stored. Written only by the
/// engine, refused in requests, and removed from every reply.
pub const TAG_ARCHIVE: &str = "workflow:archive";

// ---- Task timeouts ----

pub const TASK_TIMEOUT_TYPE_RETRY: i32 = 0;
pub const TASK_TIMEOUT_TYPE_LEASE: i32 = 1;

/// Fixed re-offer interval for a versioned task that no compatible worker has
/// claimed. A worker announce is the fast path; this is the backstop.
pub const VERSIONED_TASK_REOFFER_MS: i64 = 30_000;

/// Maximum number of `(function, version)` pairs one worker declaration may
/// carry. The bound is per request, so announce traffic cannot grow a stored
/// roster (the engine keeps none).
pub const MAX_WORKER_DECLARATION_PAIRS: usize = 256;

/// Maximum number of parked tasks one announce re-offers. The rest wait for
/// the fixed backstop.
pub const MAX_PARKED_WAKE_PER_ANNOUNCE: usize = 256;

/// Maximum number of parked task records one `run.inspect` reports.
pub const MAX_PARKED_OBSERVATIONS: usize = 256;

/// Default task retry interval in milliseconds. Configurable per
/// server instance via `OriginState::retry_ttl` /
/// `pipeline::ExecuteOptions::retry_ttl`, threaded end to end from the
/// `--retry-ttl` CLI flag.
pub const TASK_RETRY_TTL: i64 = 5_000;

/// How long a request holds the exclusive right to publish an outbox entry.
/// Well above publish latency, so only a crashed publisher's entries are
/// republished by another request. A publish that outlives it can be sent a
/// second time, which workers absorb by deduplicating.
pub const OUTBOX_LEASE_MS: i64 = 5_000;

// ---- Search ----

/// Default page size for `promise.search` / `task.search` / `schedule.search`
/// when `limit` is omitted.
pub const SEARCH_LIMIT_DEFAULT: i64 = 100;
/// Maximum page size for the search kinds; values above this are clamped.
pub const SEARCH_LIMIT_MAX: i64 = 1000;

// ---- Transport (NATS / JetStream) ----

pub const STREAM_NAME: &str = "WORKFLOW";
pub const SUBJECT_PREFIX: &str = "workflow.requests";
pub const QUEUE_GROUP: &str = "workflow-consumers";
pub const KV_BUCKET: &str = "WORKFLOW_STATE";
/// Delay before retrying a request whose durable state could not be loaded or
/// committed. A short broker-side delay lets later requests on the same
/// partition make progress while preserving unlimited retry semantics.
pub const REQUEST_REDELIVERY_DELAY: Duration = Duration::from_millis(100);
/// The KV key for debug mode. It can never collide with an origin key because
/// unpadded base64 lengths are always 0, 2, or 3 (mod 4), and "debug" is 5
/// characters (5 mod 4 = 1).
pub const DEBUG_KEY: &str = "debug";
/// Prefix of the KV keys clock probes write to, one per process so one
/// process's purge cannot erase another's probe before it is read back. Base64
/// never contains '.', so these can never collide with an origin key.
pub const CLOCK_KEY_PREFIX: &str = "clock.";

/// The KV key whose holder runs the cluster's next outbox sweep. Base64 never
/// contains '.', so it can never collide with an origin key.
pub const OUTBOX_SWEEP_KEY: &str = "outbox.sweep";

/// Whether `key` belongs to the server itself rather than to an origin.
pub fn is_reserved_key(key: &str) -> bool {
    key == DEBUG_KEY
        || key == OUTBOX_SWEEP_KEY
        || key.starts_with(CLOCK_KEY_PREFIX)
        || key.starts_with("blob.")
}

// ---- Pipeline ----

pub const MAX_CAS_RETRIES: usize = 16;

/// Claim-and-publish rounds one outbox flush makes before leaving what is left
/// to recovery. Later rounds send entries that were queued behind ones other
/// requests were still publishing.
pub const MAX_OUTBOX_ROUNDS: usize = 8;

// ---- Outbox recovery ----

/// First wait before resending an origin's outbox after its publish failed.
/// It doubles on every failed attempt up to [`OUTBOX_RETRY_MAX`].
pub const OUTBOX_RETRY_BASE: Duration = Duration::from_millis(250);
pub const OUTBOX_RETRY_MAX: Duration = Duration::from_secs(30);
/// Attempts before recovery gives an origin up to the periodic sweep.
pub const OUTBOX_RETRY_ATTEMPTS: u32 = 12;
/// How often each server tries to scan every origin for outboxes nobody is
/// sending, such as those of a server that crashed between commit and
/// publish. Twelve lease lengths: rare enough that a full key scan stays
/// cheap, frequent enough to bound how long a stranded outbox waits.
pub const OUTBOX_SWEEP_INTERVAL: Duration = Duration::from_secs(60);
/// How long claiming [`OUTBOX_SWEEP_KEY`] keeps every other server from
/// sweeping. One outbox lease short of the interval, so the holder's next tick
/// finds its own claim expired even when its timer fires a little early.
pub const OUTBOX_SWEEP_LEASE: Duration = Duration::from_secs(55);
/// How often a transport waiting to resend outboxes checks whether the one
/// resending them stopped, and the one resending them checks its connection.
pub const OUTBOX_RECOVERY_HANDOVER_CHECK: Duration = Duration::from_secs(1);
