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

/// When the unstarted backstop first saw the worker consumer pass an attempt's
/// opening event, keyed `{file_import_id}.{attempt}`.
pub const FILES_UNSTARTED_BUCKET: &str = "FILES_UNSTARTED_OBSERVATIONS";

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

/// How many budgets an unstarted observation outlives its attempt by.
pub const UNSTARTED_OBSERVATION_BUDGETS: u32 = 4;

/// How recently the worker consumer must have pulled for the unstarted
/// backstop to trust that a worker is alive.
pub const WORKER_ACTIVITY_WINDOW: Duration = Duration::from_secs(120);

/// How many times a command is retried after a stream version conflict.
pub const CONFLICT_RETRIES: ConflictRetryLimit = match NonZeroU32::new(3) {
    Some(limit) => ConflictRetryLimit::new(limit),
    None => unreachable!(),
};

/// Most events one projection pass folds.
pub const PROJECTION_BATCH: u64 = 1_000;

/// How long a failed advisory waits before the sweeper looks at it again.
pub const ADVISORY_RETRY: Duration = Duration::from_secs(10);

/// How long JetStream remembers a command's message ids, so a redelivered
/// command appends nothing twice.
pub const EVENTS_DUPLICATE_WINDOW: Duration = Duration::from_secs(15 * 60);

/// How long a max-deliveries advisory waits for the sweeper.
pub const ADVISORY_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
