//! Crate-wide constants.

use std::num::NonZeroU64;

use trogon_decider_nats::DuplicateWindow;
use trogon_decider_runtime::FrequencySnapshot;

// kv: shared NATS plumbing (event stream and command snapshot bucket).
pub const EVENTS_STREAM: &str = "SCHEDULER_EVENTS";
pub const WAKEUP_JOURNAL_BUCKET: &str = "SCHEDULER_WAKEUP_JOURNAL_V1";

/// How long the events stream remembers a `Nats-Msg-Id` it has already accepted.
///
/// Commands raised from an at-least-once delivery derive their event ids from a
/// [`CommandId`](trogon_decider_runtime::CommandId), so a redelivery republishes ids the stream has
/// seen and is deduplicated instead of appending the events twice. That only holds while the window
/// still covers the entry, so it has to outlast the longest consumer `ack_wait` (120s) by enough
/// margin to absorb a delivery that is slow rather than lost. The server's implicit default is
/// exactly 120s, which would expire at the very moment the first redelivery arrives.
pub const EVENTS_DUPLICATE_WINDOW: DuplicateWindow = match DuplicateWindow::try_new(std::time::Duration::from_secs(600))
{
    Ok(window) => window,
    Err(_) => panic!("the events duplicate window must be a window the NATS server accepts"),
};
pub const EVENTS_SUBJECT_PREFIX: &str = "scheduler.schedules.events.";
pub const EVENTS_SUBJECT_PATTERN: &str = "scheduler.schedules.events.>";
pub const COMMAND_SNAPSHOT_BUCKET: &str = "scheduler_command_snapshots";
#[cfg(feature = "command-host")]
pub(crate) const COMMAND_FINGERPRINT: &str = "scheduler-command-digest";

// reconciliation::request: scheduler-owned NATS header names.
pub(crate) const NATS_SCHEDULE_HEADER: &str = "Nats-Schedule";
pub(crate) const NATS_SCHEDULE_TARGET_HEADER: &str = "Nats-Schedule-Target";
pub(crate) const NATS_TTL_HEADER: &str = "Nats-TTL";
pub(crate) const CONTENT_TYPE_HEADER: &str = "Content-Type";
pub(crate) const TROGON_SCHEDULE_ID_HEADER: &str = "Trogon-Schedule-Id";
pub(crate) const TROGON_SCHEDULE_OCCURRENCE_SEQUENCE_HEADER: &str = "Trogon-Schedule-Occurrence-Sequence";
pub(crate) const TROGON_SCHEDULE_OCCURRENCE_AT_HEADER: &str = "Trogon-Schedule-Occurrence-At";
pub(crate) const TROGON_SCHEDULE_OCCURRENCE_EXPIRED_HEADER: &str = "Trogon-Schedule-Occurrence-Expired";
pub(crate) const TROGON_SCHEDULE_RESERVED_PREFIX: &str = "Trogon-Schedule";

pub(crate) const NATS_RESERVED_HEADERS: [&str; 7] = [
    "Nats-Msg-Id",
    "Nats-Schedule",
    "Nats-Schedule-Source",
    "Nats-Schedule-Target",
    "Nats-Schedule-Time-Zone",
    "Nats-Schedule-TTL",
    "Nats-TTL",
];

// reconciliation::reconcile
pub(crate) const CORRUPT_CHECKPOINT_PLACEHOLDER_ROUTE: &str = "trogon.scheduler.corrupt-checkpoint";

// reconciliation::wakeup
pub const RRULE_WAKEUP_FILTER: &str = "scheduler.schedules.execution.v1.rrule.>";
pub const RRULE_WAKEUP_CONSUMER: &str = "scheduler_rrule_wakeup_v1";

/// Namespace the RRULE wakeup consumer derives its command ids under.
///
/// A wakeup arrives with no identity of its own, so the command it raises is named by the
/// occurrence it fires for. Owning a namespace of its own keeps that name from colliding with any
/// other consumer that derives ids from a key rendered the same way.
pub(crate) const RRULE_WAKEUP_COMMAND_NAMESPACE: uuid::Uuid = uuid::uuid!("8f3010b7-03cf-47cb-8952-9ceaaa2acf11");

// reconciliation::schedule_subject
pub(crate) const EXECUTION_SUBJECT_PREFIX: &str = "scheduler.schedules.execution.v1";
pub(crate) const EVENT_SUBJECT_PREFIX: &str = "scheduler.schedules.events";
pub(crate) const RRULE_WAKEUP_SUBJECT_PREFIX: &str = "scheduler.schedules.execution.v1.rrule";
/// Namespace reserved for scheduler-internal sentinel routes (e.g. the
/// corrupt-checkpoint placeholder). Reserving it at request validation keeps
/// sentinel routes unclaimable by user schedules, so sentinel detection can
/// never misclassify a real schedule.
pub(crate) const SCHEDULER_INTERNAL_PREFIX: &str = "trogon.scheduler";

// reconciliation::go_duration
pub(crate) const GO_DURATION_MAX_NANOS: u128 = i64::MAX as u128;

// execution::checkpoints::store
pub(crate) const CHECKPOINT_KEY_PREFIX: &str = "v1.";

// execution::worker::consumer
/// Event stream the scheduler consumes persisted schedule events from.
pub const SCHEDULE_EVENT_STREAM: &str = EVENTS_STREAM;
/// Subject the scheduler consumer filters on. Must stay
/// `{EVENT_SUBJECT_PREFIX}.>`; a test enforces the
/// derivation since consts cannot be concatenated at compile time.
pub const SCHEDULE_EVENT_FILTER: &str = EVENTS_SUBJECT_PATTERN;
/// Durable name the scheduler pull consumer registers under.
pub const SCHEDULE_EVENT_CONSUMER: &str = "scheduler_execution_v1";
/// KV bucket holding the rebuildable scheduler checkpoint cache.
pub const SCHEDULE_STATE_BUCKET: &str = "SCHEDULER_SCHEDULE_STATE";
/// Execution schedule stream (must be provisioned with `AllowMsgSchedules`).
pub const SCHEDULE_EXECUTION_STREAM: &str = "SCHEDULER_SCHEDULE_EXECUTION";

// execution::worker::dispatcher
/// Deliveries after which a missing-checkpoint record stops retrying and is
/// poisoned with a durable failure record. With the consumer's `max_deliver: -1`
/// and the 30s nak-delay cap this bounds the retry window to roughly an hour
/// instead of occupying an ack-pending slot forever.
pub(crate) const MISSING_CHECKPOINT_DELIVERY_CEILING: i64 = 120;

// execution::execution_schedules
pub(crate) const NATS_MSG_ID_HEADER: &str = "Nats-Msg-Id";

// query_host
#[cfg(feature = "command-host")]
pub(crate) const QUERY_CONCURRENCY: usize = 8;

// projections::schedules::storage
/// KV bucket holding the schedules read model.
pub const SCHEDULES_BUCKET: &str = "scheduler_schedules";

/// Key of the catch-up checkpoint entry within [`SCHEDULES_BUCKET`].
///
pub const SCHEDULES_CHECKPOINT_KEY: &str = "_query.schedules.read_model.v3.last_event_sequence";

// projections::postgres::store
/// This projection's id in the shared `jetstream_projection_checkpoint` table.
#[cfg(feature = "postgres")]
pub(crate) const SCHEDULES_CHECKPOINT_ID: &str = "schedules_read_model";

/// How long one read or write may take, so a database that stops answering
/// without closing its connections counts as unavailable. Shorter than the
/// default NATS request timeout, so query callers still get a reply.
#[cfg(feature = "postgres")]
pub(crate) const POSTGRES_STATEMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Bound for the one statement whose cost grows with the whole table.
#[cfg(feature = "postgres")]
pub(crate) const POSTGRES_RECONCILE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(feature = "postgres")]
macro_rules! select_columns {
    () => {
        "SELECT schedule_id, status, completed, next_occurrence_at, last_occurrence_at, \
         schedule_kind, at_at, every_seconds, every_nanos, cron_expr, rrule, rrule_dtstart, timezone, timezone_version, rrule_rdate, rrule_exdate, \
         delivery_kind, delivery_subject, delivery_ttl_seconds, delivery_ttl_nanos, delivery_source_subject, \
         message_content_type, message_body, message_headers, catchup_window_seconds, catchup_window_nanos, every_starts_at \
         FROM schedules_projection"
    };
}

#[cfg(feature = "postgres")]
pub(crate) const SELECT_PROJECTION_BY_ID: &str = concat!(select_columns!(), " WHERE schedule_id = $1");
#[cfg(feature = "postgres")]
pub(crate) const SELECT_ALL_PROJECTIONS: &str = concat!(
    select_columns!(),
    " WHERE $1::text IS NULL OR starts_with(schedule_id, $1) ORDER BY schedule_id"
);

// projections::postgres::postgres_url
#[cfg(feature = "postgres")]
pub(crate) const POSTGRES_URL_SCHEMES: [&str; 2] = ["postgres", "postgresql"];
#[cfg(feature = "postgres")]
pub(crate) const ENV_PGSSLMODE: &str = "PGSSLMODE";
#[cfg(feature = "postgres")]
pub(crate) const ENV_PGSSLROOTCERT: &str = "PGSSLROOTCERT";
#[cfg(feature = "postgres")]
pub(crate) const SSL_MODE_QUERY_KEYS: [&str; 2] = ["sslmode", "ssl-mode"];
#[cfg(feature = "postgres")]
pub(crate) const SSL_ROOT_CERT_QUERY_KEYS: [&str; 3] = ["sslrootcert", "ssl-root-cert", "ssl-ca"];
#[cfg(feature = "postgres")]
pub(crate) const PEM_BEGIN_MARKER: &str = "-----BEGIN CERTIFICATE-----";
#[cfg(feature = "postgres")]
pub(crate) const PEM_END_MARKER: &str = "-----END CERTIFICATE-----";

// commands::domain::recurrence
/// One-shot schedules past-due by no more than this window still fire: the
/// execution stream fires an `@at` in the past immediately, so a schedule that
/// is late only because of processing lag is delivered instead of silently
/// expired. Anything older (e.g. replayed history) completes without firing.
pub(crate) const PAST_AT_GRACE: chrono::Duration = PAST_OCCURRENCE_GRACE;

/// Occurrences whose due instant is at most this far in the past are still armed,
/// absorbing scheduling/processing latency around recently due occurrences.
pub(crate) const PAST_OCCURRENCE_GRACE: chrono::Duration = chrono::Duration::minutes(5);
pub(crate) const DEFAULT_CATCHUP_WINDOW: std::time::Duration =
    std::time::Duration::from_secs(PAST_OCCURRENCE_GRACE.num_seconds() as u64);

// commands::snapshot
pub(crate) const COMMAND_SNAPSHOT_EVERY: NonZeroU64 = NonZeroU64::new(32).unwrap();

pub(crate) const COMMAND_SNAPSHOT_POLICY: FrequencySnapshot = FrequencySnapshot::new(COMMAND_SNAPSHOT_EVERY);

// telemetry::metrics
pub(crate) const METER_NAME: &str = "trogon-scheduler";
