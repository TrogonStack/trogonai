//! Names of the Files service's subjects, streams, buckets and consumers
//! (ADR#0108, sections 5 to 7).

use std::num::NonZeroU32;
use std::time::Duration;

use trogon_decider_runtime::ConflictRetryLimit;

/// First token of every Files request subject. Commands arrive on
/// `files.{kind}.{id}.DeciderService.Decide` and the query on
/// `files.{kind}.{id}.FileImportService.GetFileImport`.
pub const FILES_SUBJECT_PREFIX: &str = "files";

pub const FILES_QUEUE_GROUP: &str = "files";

/// Longest error message a reply carries. The message travels in a header and
/// again in the body, and both must fit under the server's `max_payload`.
pub const MAX_ERROR_TEXT_BYTES: usize = 1024;

/// Ends an error message cut to [`MAX_ERROR_TEXT_BYTES`].
pub const ERROR_TEXT_TRUNCATION_MARK: &str = "...";

/// Most command and query requests one host answers at once. Further requests
/// wait in the subscription instead of piling up as tasks and storage reads.
pub const MAX_IN_FLIGHT_REQUESTS: usize = 64;

/// How long a stopping host waits for admitted requests to answer.
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(10);

pub const FILE_IMPORT_SERVICE_NAME: &str = "FileImportService";

pub const GET_FILE_IMPORT_METHOD_NAME: &str = "GetFileImport";

/// Every `FileImport` stream is `trogonai.files.events.imports.{file_import_id}`.
pub const FILES_EVENT_SUBJECT_PREFIX: &str = "trogonai.files.events.imports";

pub const FILES_EVENTS_STREAM: &str = "FILES_EVENTS";

pub const FILES_SNAPSHOT_BUCKET: &str = "FILES_SNAPSHOTS";

pub const FILES_OBJECT_BUCKET: &str = "files";

pub const FILES_WORKER_CONSUMER: &str = "files-import-worker";

pub const FILES_ADVISORY_STREAM: &str = "FILES_ADVISORIES";

pub const FILES_SWEEPER_CONSUMER: &str = "files-abandonment-sweeper";

/// When the worker took the last delivery of an attempt's opening event,
/// keyed `{file_import_id}.{attempt}`. The backstop abandons an attempt only
/// after that delivery's ack wait ran out.
pub const FILES_LAST_DELIVERY_BUCKET: &str = "FILES_LAST_DELIVERIES";

/// The prefix JetStream gives the stream behind an object bucket.
pub const OBJECT_STREAM_PREFIX: &str = "OBJ_";

/// The subject prefix of an object bucket's chunk messages, followed by
/// `{bucket}.C.{nuid}`.
pub const OBJECT_SUBJECT_PREFIX: &str = "$O";

/// The sweeper's projection cursor and its set of open attempts.
pub const FILES_SWEEP_BUCKET: &str = "FILES_SWEEP";

pub const SWEEP_CURSOR_KEY: &str = "cursor";

pub const SWEEP_OPEN_KEY_PREFIX: &str = "open";

/// Most messages the worker holds at once; the worker consumer's
/// `max_ack_pending` is the same number.
pub const FETCH_CAP: usize = 4;

/// Redelivery backoff of the worker consumer. The consumer itself sets no
/// JetStream `BackOff`: the worker naks with these delays.
pub const REDELIVERY_BACKOFF: [Duration; 4] = [
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
];

pub const MAX_DELIVER: u32 = 5;

pub const ACK_WAIT: Duration = Duration::from_secs(60);

/// Slack added to the derived delivery budget for clock skew between the
/// worker and the sweeper.
pub const BUDGET_MARGIN: Duration = Duration::from_secs(60);

/// How many budgets a last-delivery record outlives its attempt by.
pub const LAST_DELIVERY_RECORD_BUDGETS: u32 = 4;

/// The part of a delivery's ack wait kept for recording its outcome: fetching
/// and storing must finish before `ack_wait - DELIVERY_RECORD_RESERVE` so the
/// worker settles a delivery before JetStream hands it to another worker.
pub const DELIVERY_RECORD_RESERVE: Duration = Duration::from_secs(10);

/// How many times a command is retried after a stream version conflict.
pub const CONFLICT_RETRIES: ConflictRetryLimit = match NonZeroU32::new(3) {
    Some(limit) => ConflictRetryLimit::new(limit),
    None => unreachable!(),
};

/// How many times the sweeper rereads a projection row another sweeper
/// changed under it before leaving the row to a later pass.
pub const PROJECTION_ROW_RETRIES: u32 = 3;

/// Most events one projection pass folds.
pub const PROJECTION_BATCH: u64 = 1_000;

/// How long a failed advisory waits before the sweeper looks at it again.
pub const ADVISORY_RETRY: Duration = Duration::from_secs(10);

/// How long the sweeper holds an advisory before JetStream redelivers it.
pub const ADVISORY_ACK_WAIT: Duration = Duration::from_secs(30);

/// How many times the sweeper takes one advisory. One it keeps failing on is
/// dropped: the last delivery backstop still closes its attempt.
pub const ADVISORY_MAX_DELIVER: i64 = 20;

/// Most advisories the sweeper holds unacknowledged at once.
pub const ADVISORY_MAX_ACK_PENDING: i64 = 64;

/// How long JetStream remembers a command's message ids, so a redelivered
/// command appends nothing twice.
pub const EVENTS_DUPLICATE_WINDOW: Duration = Duration::from_secs(15 * 60);

/// How long a max-deliveries advisory waits for the sweeper.
pub const ADVISORY_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
