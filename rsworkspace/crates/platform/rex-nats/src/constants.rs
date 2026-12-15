//! Protocol and runtime constants for the Rex adapter.

use std::time::Duration;

pub(crate) const NATS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const JETSTREAM_ACK_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
pub(crate) const MAX_REBUILD_EVENTS: usize = 256;
pub(crate) const MAX_PENDING_SIGNALS: usize = 32;
pub(crate) const REBUILD_RETRY_INITIAL: Duration = Duration::from_millis(100);
pub(crate) const REBUILD_RETRY_MAX: Duration = Duration::from_secs(5);
pub(crate) const DEFAULT_SNAPSHOT_PAGE_BYTES: usize = 256 * 1024;
/// Session-grant checks also create snapshots, so limit the cache even within one TTL.
pub(crate) const SNAPSHOT_CACHE_CAPACITY: usize = 64;
pub(crate) const TERMINAL_CREATOR: &str = "com.superlogical.terminal";
pub(crate) const ERROR_DOMAIN: &str = "trogonai.rex.v1";

pub const CONTENT_TYPE_PROTOBUF: &str = "application/protobuf";
pub const STREAM_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const STREAM_MAX_BYTES: i64 = 10 * 1024 * 1024 * 1024;
pub const STREAM_MAX_MSG_SIZE: i32 = 1024 * 1024;
pub const STREAM_DUPLICATE_WINDOW: Duration = Duration::from_secs(2 * 60);

/// NATS micro service name used in subjects and discovery.
pub const MICRO_SERVICE_NAME: &str = "RexAdapter";
/// NATS micro queue group shared by adapter replicas.
pub const QUEUE_GROUP: &str = "q";
/// Durable event stream. Requests, replies, input, and screens are never
/// captured by it.
pub const EVENT_STREAM_NAME: &str = "REX_EVENTS";
/// Rex API revision used by the first implementation slice.
pub const REX_API_REVISION: u32 = 31;
/// Oldest Rex API revision the first slice can negotiate.
pub const REX_MIN_API_REVISION: u32 = 31;
/// Default snapshot pin lifetime.
pub const SNAPSHOT_TTL_SECS: u64 = 60;
/// Default detached-block reconciliation interval.
pub const RECONCILE_INTERVAL_SECS: u64 = 30;
/// Default screen page size.
pub const DEFAULT_SCREEN_PAGE_BYTES: u32 = 64 * 1024;
/// Hard cap on one input request.
pub const MAX_INPUT_BYTES: usize = 16 * 1024;

/// Subject contract roots and version.
pub const SUBJECT_PREFIX: &str = "rex";
pub const SUBJECT_VERSION: &str = "v1";
pub const HOST_ROOT: &str = "host";
pub const REQUESTS_ROOT: &str = "requests";
pub const EVENTS_ROOT: &str = "events";
pub const SIGNALS_ROOT: &str = "signals";

/// JetStream filter for the durable event stream.
pub const EVENT_STREAM_FILTER: &str = "rex.v1.host.*.events.>";

/// ADR 0055 subject ceiling.
pub const MAX_SUBJECT_TOKENS: usize = 16;

/// Longest host, session, window, or block subject token.
pub const MAX_ENTITY_TOKEN_BYTES: usize = 64;
