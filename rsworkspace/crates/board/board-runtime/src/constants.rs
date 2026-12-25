use std::time::Duration;

pub(crate) const WORKFLOW_REPOSITORY_HEADER: &str = "actor-workflow-repository-id";

pub(crate) const VERCEL_OCCURRENCE: &str = "board.schedule.vercel.";

pub(crate) const ORIGINAL_RECORDED_AT: &str = "transfer-original-recorded-at";

/// Each thread subscription is one subject under this scope, keyed by its owner and thread digest.
pub(crate) const SUBSCRIPTIONS_SCOPE: &str = "trogonai.board.v1.events.tenant.subscriptions";
/// Each recipient's durable inbox is one subject under this scope, keyed by board and identity.
pub(crate) const INBOX_SCOPE: &str = "trogonai.board.v1.events.tenant.inbox";
pub(crate) const INBOX_SCAN_PAGE: usize = 256;
pub(crate) const INBOX_SCAN_CONFLICT_RETRIES: usize = 32;
pub(crate) const TRIAGE_REVIEW_SOURCE_PREFIX: &str = "triage:";
/// Permission attention uses the same durable review-retraction primitive as
/// triage, while keeping its source namespace separate from triage decisions.
pub(crate) const PERMISSION_REVIEW_SOURCE_PREFIX: &str = "permission:";
/// Each idempotent request binding is one subject under this scope, keyed by its slot digest.
pub(crate) const REQUESTS_SCOPE: &str = "trogonai.board.v1.events.tenant.requests";
/// Each saved view catalog is one subject under this scope, keyed by its catalog path.
pub(crate) const VIEWS_SCOPE: &str = "trogonai.board.v1.events.tenant.views";
/// Each direct attachment upload is one subject under this scope, keyed by its board and attachment id.
pub(crate) const UPLOADS_SCOPE: &str = "trogonai.board.v1.events.tenant.uploads";
/// Each Board's GitHub automation aggregate is one subject under this scope.
pub(crate) const GITHUB_AUTOMATION_SCOPE: &str = "trogonai.board.v1.events.github_automation";
/// The tenant's project catalog is one aggregate under this scope.
pub(crate) const PROJECTS_SCOPE: &str = "trogonai.board.v1.events.tenant.projects";
/// Longest keyed stream aggregate key, in bytes.
pub(crate) const KEYED_STREAM_KEY_LIMIT: usize = 256;

/// Times an optimistic Thread write decides again after losing a revision race before it reports
/// the conflict.
pub(crate) const THREAD_WRITE_ATTEMPTS: usize = 16;

/// Connectors register sync keys under this platform name when their copies are Slack messages.
pub(crate) const SLACK_SYNC_PLATFORM: &str = "slack";

/// The longest provider file name an imported attachment keeps.
pub(crate) const MAX_PROVIDER_FILE_NAME: usize = 1000;
/// The longest media type an imported attachment keeps.
pub(crate) const MAX_PROVIDER_FILE_MEDIA_TYPE: usize = 255;
/// The longest provider URL an imported attachment keeps as a location hint.
pub(crate) const MAX_PROVIDER_FILE_URL: usize = 2048;
/// The longest markdown a connector message keeps, in UTF-16 code units.
pub(crate) const MAX_MARKDOWN: usize = 10000;

macro_rules! ulid_form {
    () => {
        "26 lowercase ULID characters (digits and letters except i, l, o, u; the first is 0-7)"
    };
}
pub(crate) const INVALID_BOARD_ID: &str = concat!(
    "invalid board id: expected `brd_` followed by ",
    ulid_form!(),
    ", such as brd_01hzx3k5m7n9p1q3r5s7t9v0w2. Board IDs are issued when a board is created, so ask whoever runs the board for yours; a guessed one never matches"
);
pub(crate) const INVALID_THREAD_ID: &str = concat!(
    "invalid thread id: expected `thr_` followed by ",
    ulid_form!(),
    ", such as thr_01hzx3k5m7n9p1q3r5s7t9v0w2. ListTasks or ListThreads returns the thread IDs of a board"
);

/// How long a reactor may work on a message before the server delivers it again.
pub(crate) const DURABLE_ACK_WAIT: Duration = Duration::from_secs(120);
/// How many messages of one consumer a reactor works on at once.
pub(crate) const DURABLE_CONCURRENCY: usize = 8;
pub(crate) const DURABLE_REOPEN_DELAY: Duration = Duration::from_secs(1);
pub(crate) const DURABLE_RETRY_CEILING: Duration = Duration::from_secs(30);

/// How many stored events one watcher step looks through for the next one the watcher may see.
pub(crate) const WATCHER_SCAN: usize = 128;
