use std::time::Duration;

use uuid::Uuid;

/// Tenant-wide KV bucket of attachment import index entries.
pub(crate) const INDEX_BUCKET: &str = "board-attachment-imports";

/// How many times an index write or expected-revision delete rereads a
/// concurrently changed entry before leaving it to a later pass.
pub(crate) const INDEX_RETRIES: u32 = 16;

/// The actor Board records on process-manager commands.
pub(crate) const ACTOR: &str = "board.attachment-imports";

/// Namespace of the deterministic command ids the process manager sends.
pub(crate) const COMMAND_NAMESPACE: Uuid = Uuid::from_bytes(*b"board-files-cmd1");

/// Files' event stream and subject prefix.
pub(crate) const FILES_EVENT_STREAM: &str = "FILES_EVENTS";
pub(crate) const FILES_EVENT_SUBJECT_PREFIX: &str = "trogonai.files.events.imports";

/// Durable consumers on the Files and Board event streams.
pub(crate) const FILES_WAKE_CONSUMER: &str = "board-attachment-imports-files";
pub(crate) const BOARD_TRIGGER_CONSUMER: &str = "board-attachment-imports-board";

/// Subject tokens of the Files command and query endpoints.
pub(crate) const FILES_SUBJECT_PREFIX: &str = "files";
pub(crate) const FILES_PRINCIPAL_KIND: &str = "service";
pub(crate) const DECIDER_SERVICE: &str = "DeciderService";
pub(crate) const DECIDE_METHOD: &str = "Decide";
pub(crate) const FILE_IMPORT_SERVICE: &str = "FileImportService";
pub(crate) const GET_FILE_IMPORT_METHOD: &str = "GetFileImport";

/// Files refusals after which redelivering the same command cannot make
/// progress. `FILE_IMPORT_STATE_CORRUPT` is deliberately absent: it is a
/// storage fault and stays retryable.
pub(crate) const TERMINAL_FILE_REFUSAL_REASONS: &[&str] = &[
    "ATTEMPTS_EXHAUSTED",
    "FILE_IMPORT_NOT_FOUND",
    "PROVIDER_REF_MISMATCH",
    "UNKNOWN_REQUESTER",
];

/// Environment that names Board's service principal to Files and the
/// connection Board resolves for provider files.
pub(crate) const FILES_PRINCIPAL_ENV: &str = "BOARD_FILES_PRINCIPAL_ID";
pub(crate) const FILES_SUBJECT_ENV: &str = "BOARD_FILES_SUBJECT_PREFIX";
pub(crate) const CONNECTION_PROJECT_ENV: &str = "BOARD_FILES_CONNECTION_PROJECT";
pub(crate) const CONNECTION_ID_ENV: &str = "BOARD_FILES_CONNECTION_ID";

/// How long a recorded attachment step may run before another worker may take
/// it over.
pub(crate) const ATTEMPT_LEASE: Duration = Duration::from_secs(60);

/// The wake-up consumer counts every Files event it has not acknowledged, so
/// it is sized for the whole event rate, not only outcomes.
pub(crate) const WAKE_MAX_ACK_PENDING: i64 = 256;

/// How many stream events one trigger or wake pass processes before it leaves
/// the rest to the next pass.
pub(crate) const EVENT_BATCH: usize = 64;
/// How long a pass waits for stream events when none are ready.
pub(crate) const EVENT_POLL: Duration = Duration::from_millis(250);
/// How long a running manager waits for stream events before it asks again.
pub(crate) const EVENT_WAIT: Duration = Duration::from_secs(30);
/// How long a running manager pauses between two waits.
pub(crate) const EVENT_PAUSE: Duration = Duration::from_secs(1);

/// How often the index is walked. Stream events settle an import as they arrive; the walk picks up
/// an entry whose event was lost or whose step crashed.
pub(crate) const SWEEP_INTERVAL: Duration = Duration::from_secs(30);
