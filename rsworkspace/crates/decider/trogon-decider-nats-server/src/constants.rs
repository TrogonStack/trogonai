//! Wire and configuration constants for the ADR#0057 binding.

use std::time::Duration;

/// How long the host waits for its first NATS connection.
pub const NATS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Subject namespace a host answers under when none is configured.
pub const DEFAULT_SUBJECT_PREFIX: &str = "decider";

/// Queue group replicas share so a command reaches exactly one of them.
pub const DEFAULT_QUEUE_GROUP: &str = "q";

/// JetStream stream holding decider events when none is configured.
pub const DEFAULT_EVENTS_STREAM: &str = "DECIDER_EVENTS";

/// Key/Value bucket holding decider snapshots when none is configured.
pub const DEFAULT_SNAPSHOT_BUCKET: &str = "DECIDER_SNAPSHOTS";

/// Number of events between snapshots when the operator has not set a cadence.
pub const DEFAULT_SNAPSHOT_EVERY_EVENTS: u64 = 32;

/// Object store bucket holding decider components when none is configured.
pub const DEFAULT_MODULE_BUCKET: &str = "DECIDER_MODULES";

/// Module store scheme naming a JetStream object store bucket.
pub const MODULE_STORE_OBJECT_SCHEME: &str = "objectstore";

/// Module store scheme naming a local directory.
pub const MODULE_STORE_DIRECTORY_SCHEME: &str = "file";

/// Concurrent executions allowed when no admission limit is configured.
///
/// Bounded rather than unbounded by default: the limit exists to cap how many
/// guest linear memories can be alive at once, and a host that only gains that
/// cap once someone configures it does not have it on the day it matters.
pub const DEFAULT_ADMISSION_LIMIT: usize = 32;

/// How long JetStream remembers an event id when none is configured.
///
/// The idempotency guarantee a `Trogon-Command-Id` buys is only as long as this
/// window: past it, JetStream has forgotten the derived event ids and a retry
/// appends a second copy. Two minutes matches the NATS server's own default, so
/// an unconfigured host behaves the way its operators already expect.
pub const DEFAULT_DUPLICATE_WINDOW_SECS: u64 = 120;

/// Segment between a module's name and a stream id in an event subject.
pub const EVENT_SUBJECT_SEGMENT: &str = "events";

/// Prefix every `CommandType` carries, per the canonical `Any` type URL form.
pub const TYPE_URL_PREFIX: &str = "type.googleapis.com/";

/// The protobuf service this host answers for, per ADR#0016.
pub const DECIDER_SERVICE_NAME: &str = "DeciderService";

/// The one `rpc` that service declares, and so the one endpoint it exposes.
pub const DECIDE_METHOD_NAME: &str = "Decide";

/// The NATS wildcard matching exactly one subject token.
pub const SUBJECT_TOKEN_WILDCARD: &str = "*";

/// Stands in for each wildcard when the subscription is checked as the
/// shortest subject it can match.
pub const NARROWEST_TOKEN: &str = "_";

/// Tenant position of a host inside a tenant's own account, whose subjects
/// carry no tenant token.
pub const TENANT_POSITION_ABSENT: &str = "absent";

/// Tenant position of a host in the platform account, whose subjects lead with
/// the tenant they were published for.
///
/// A host refuses to start at it until decider state is scoped by tenant.
pub const TENANT_POSITION_WILDCARD: &str = "wildcard";

/// The developer-facing description on a service error, per ADR#0016.
pub const NATS_SERVICE_ERROR_HEADER: &str = "Nats-Service-Error";

/// The canonical `google.rpc.Code` on a service error, per ADR#0016.
///
/// Its presence, and nothing about the body, is what makes a reply an error.
pub const NATS_SERVICE_ERROR_CODE_HEADER: &str = "Nats-Service-Error-Code";

/// Payload encoding header. Protobuf is the only encoding this binding accepts.
pub const CONTENT_TYPE_HEADER: &str = "Content-Type";

/// The only `Content-Type` a decider command may carry.
pub const PROTOBUF_CONTENT_TYPE: &str = "application/protobuf";

/// Environment variable naming the subject namespace.
pub const ENV_DECIDER_SUBJECT_PREFIX: &str = "DECIDER_SUBJECT_PREFIX";

/// Environment variable naming the tenant position the host subscribes with.
///
/// A host serves one tenant account until decider state is scoped by tenant,
/// so only [`TENANT_POSITION_ABSENT`] starts one.
pub const ENV_DECIDER_TENANT_POSITION: &str = "DECIDER_TENANT_POSITION";

/// Environment variable naming the queue group.
pub const ENV_DECIDER_QUEUE_GROUP: &str = "DECIDER_QUEUE_GROUP";

/// Environment variable naming the JetStream stream that holds decider events.
pub const ENV_DECIDER_EVENTS_STREAM: &str = "DECIDER_EVENTS_STREAM";

/// Environment variable naming the Key/Value bucket that holds snapshots.
pub const ENV_DECIDER_SNAPSHOT_BUCKET: &str = "DECIDER_SNAPSHOT_BUCKET";

/// Number of replayed and appended events between snapshots. Zero disables writes.
pub const ENV_DECIDER_SNAPSHOT_EVERY_EVENTS: &str = "DECIDER_SNAPSHOT_EVERY_EVENTS";

/// Environment variable carrying a comma-separated list of `{name}@{version}`
/// module references.
pub const ENV_DECIDER_MODULES: &str = "DECIDER_MODULES";

/// Environment variable naming the store those references resolve against.
pub const ENV_DECIDER_MODULE_STORE: &str = "DECIDER_MODULE_STORE";

/// Environment variable carrying the admission limit, per ADR#0028.
pub const ENV_DECIDER_ADMISSION_LIMIT: &str = "DECIDER_ADMISSION_LIMIT";

/// Environment variable carrying the per-command replay ceiling.
pub const ENV_DECIDER_REPLAY_LIMIT: &str = "DECIDER_REPLAY_LIMIT";

/// Environment variable carrying the JetStream duplicate window, in seconds.
pub const ENV_DECIDER_DUPLICATE_WINDOW_SECS: &str = "DECIDER_DUPLICATE_WINDOW_SECS";

/// Separator between a module's name and version, as an operator writes it.
pub const MODULE_REFERENCE_SEPARATOR: char = '@';

/// Separator the object-store key uses instead, since object names admit `/`
/// and reject `@`.
pub const MODULE_OBJECT_KEY_SEPARATOR: char = '/';

/// The reason space the host itself owns, as `ErrorInfo.domain`.
///
/// The proto package rather than a DNS name: it is the identifier this host's
/// wire contract already publishes, so a caller reading `domain` can find the
/// reasons it groups without being told where to look. A rejection uses the
/// module's name instead, because the module, not the host, owns that code.
pub const DECIDER_ERROR_DOMAIN: &str = "trogonai.decider.v1";

/// The reason a query names a service or method this host does not answer.
pub const QUERY_UNROUTABLE_REASON: &str = "QUERY_UNROUTABLE";

/// The reason a query's content type or payload is malformed.
pub const QUERY_REQUEST_MALFORMED_REASON: &str = "QUERY_REQUEST_MALFORMED";

/// Longest error message a query reply carries.
///
/// The message travels in a header and again in the body, and both must fit
/// under the server's `max_payload`.
pub const MAX_ERROR_TEXT_BYTES: usize = 1024;

/// Ends an error message cut to [`MAX_ERROR_TEXT_BYTES`].
pub const ERROR_TEXT_TRUNCATION_MARK: &str = "...";

/// The quota a shed command contended for, as `QuotaFailure.Violation.quota_metric`.
pub const CONCURRENCY_QUOTA_METRIC: &str = "trogonai.decider.v1/concurrent_executions";
