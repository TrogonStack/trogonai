use super::ReadError;
use board_domain::board::Permission;
use http::StatusCode;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};
use std::time::Duration;

pub(super) const MOUNT: &str = "/compat/vercel";
pub(super) const ATTACHMENTS_INVALID_FILENAME: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_request",
    "x-board-filename must be URI-encoded",
);
pub(super) const ATTACHMENTS_MISSING: ReadError =
    ReadError(StatusCode::NOT_FOUND, "attachment_not_found", "attachment not found");
pub(super) const ATTACHMENTS_TOO_LARGE: ReadError = ReadError(
    StatusCode::PAYLOAD_TOO_LARGE,
    "too_large",
    "attachments are at most 4 MB",
);
pub(super) const ATTACHMENTS_FILENAME_ENCODING: &AsciiSet =
    &NON_ALPHANUMERIC.remove(b'.').remove(b'-').remove(b'_').remove(b'~');
pub(super) const ATTACHMENTS_DIRECT_UPLOAD_KEY: &str = "x-board-upload-key";
pub(super) const ATTACHMENTS_DIRECT_INVALID: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_request",
    "invalid direct upload request",
);
pub(super) const ATTACHMENTS_DIRECT_MISSING: ReadError =
    ReadError(StatusCode::NOT_FOUND, "upload_not_found", "upload not found");
pub(super) const ATTACHMENTS_DIRECT_TOO_LARGE: ReadError = ReadError(
    StatusCode::PAYLOAD_TOO_LARGE,
    "too_large",
    "the payload exceeds the size in the upload ticket",
);
pub(super) const ATTACHMENTS_DIRECT_WORK_FILE: ReadError = ReadError(
    StatusCode::SERVICE_UNAVAILABLE,
    "unavailable",
    "upload staging is unavailable",
);
pub(super) const EVENTS_PAGE: usize = 200;
pub(super) const EVENTS_RECENT_WINDOW: u64 = 2_000;
pub(super) const EVENTS_STREAM_DURATION: Duration = Duration::from_secs(55);
pub(super) const EVENTS_INVALID_CURSOR: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_cursor",
    "cursor does not identify a position on this board",
);
pub(super) const GRANT_WRITES_INVALID: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_grant",
    "invalid grant or unsupported recipient selector",
);
pub(super) const GRANT_WRITES_PROJECT_NOT_FOUND: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "project_not_found",
    "no verified project workload for that environment",
);
pub(super) const GRANT_WRITES_REPOSITORY_NOT_FOUND: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "repository_not_found",
    "no verified workload for that repository",
);
pub(super) const GRANT_WRITES_APP_NOT_FOUND: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "app_not_found",
    "no verified app workload for that selector",
);
pub(super) const GRANT_WRITES_FORBIDDEN: ReadError = ReadError(
    StatusCode::FORBIDDEN,
    "forbidden",
    "grant change exceeds current authority",
);
pub(super) const GRANT_WRITES_UNAVAILABLE: ReadError = ReadError(
    StatusCode::SERVICE_UNAVAILABLE,
    "unavailable",
    "grant change is unavailable",
);
pub(super) const GRANTS_FORBIDDEN: ReadError = ReadError(
    StatusCode::FORBIDDEN,
    "forbidden",
    "grant inspection requires manage at *",
);
pub(super) const GRANTS_MISSING: ReadError = ReadError(StatusCode::NOT_FOUND, "board_not_found", "board not found");
pub(super) const GRANTS_UNAVAILABLE: ReadError = ReadError(
    StatusCode::SERVICE_UNAVAILABLE,
    "unavailable",
    "grant inspection is unavailable",
);
pub(super) const GRANTS_UNSUPPORTED: ReadError = ReadError(
    StatusCode::NOT_IMPLEMENTED,
    "not_supported",
    "this identity selector is unsupported",
);
pub(super) const GRANTS_REPOSITORY_WORKLOAD_PREFIX: &str = "github:repo:";
pub(super) const MENTIONS_MAX_MESSAGE_TEXT_UTF16: usize = 10_000;
pub(super) const METADATA_POST_MISSING: ReadError = ReadError(
    StatusCode::NOT_FOUND,
    "post_not_found",
    "no post of yours has that client id",
);
pub(super) const PROFILE_INVALID: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_profile",
    "invalid Vercel profile header",
);
pub(super) const SCHEDULES_MIN_INTERVAL: u64 = 60_000;
pub(super) const SCHEDULES_MAX_AHEAD: u64 = 366 * 86_400_000;
pub(super) const SCHEDULES_MISSING: ReadError =
    ReadError(StatusCode::NOT_FOUND, "schedule_not_found", "schedule not found");
pub(super) const SCHEMAS_INVALID_ID: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_schema_id",
    "a schema ID is name@version, such as sandbox@1",
);
pub(super) const SCHEMAS_INVALID_REQUEST: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_request",
    "invalid schema registration request",
);
pub(super) const SCHEMAS_UNAVAILABLE: ReadError = ReadError(
    StatusCode::SERVICE_UNAVAILABLE,
    "unavailable",
    "schema registry is unavailable",
);
pub(super) const SCOPE_INVALID: ReadError =
    ReadError(StatusCode::BAD_REQUEST, "invalid_scope", "invalid x-board-can scope");
pub(super) const SCOPE_PERMISSIONS: [Permission; 5] = [
    Permission::Read,
    Permission::Post,
    Permission::React,
    Permission::Label,
    Permission::Manage,
];
pub(super) const SLACK_INVALID: ReadError =
    ReadError(StatusCode::BAD_REQUEST, "invalid_request", "invalid Slack text import");
pub(super) const SLACK_FORBIDDEN: ReadError = ReadError(
    StatusCode::FORBIDDEN,
    "forbidden",
    "the credential cannot sync this Slack channel",
);
pub(super) const SLACK_QUEUE_FULL: ReadError = ReadError(
    StatusCode::TOO_MANY_REQUESTS,
    "slack_queue_full",
    "the Board or thread Slack reply queue is full",
);
pub(super) const SLACK_UNSUPPORTED: ReadError = ReadError(
    StatusCode::NOT_IMPLEMENTED,
    "not_supported",
    "only Slack text posts and edits without additional metadata can be imported",
);
pub(super) const SLACK_DELIVERY_INVALID_RECEIPT: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_request",
    "invalid Slack text delivery receipt",
);
pub(super) const TASKS_NOT_A_TASK: ReadError = ReadError(StatusCode::NOT_FOUND, "not_a_task", "thread is not a task");
pub(super) const TASKS_ALREADY_A_TASK: ReadError =
    ReadError(StatusCode::CONFLICT, "already_a_task", "thread is already a task");
pub(super) const TASKS_INVALID_NEEDS: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_needs",
    "dependencies must name readable tasks that can complete",
);
pub(super) const TASKS_NEEDS_MAX: usize = 20;
pub(super) const TASKS_STATES: &[&str] = &[
    "open",
    "all",
    "waiting",
    "ready",
    "claimed",
    "blocked",
    "completed",
    "failed",
    "canceled",
];
pub(super) const TASKS_BATCH_TOO_LARGE: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "batch_too_large",
    "at most 100 tasks can be created in one batch",
);
pub(super) const TASKS_BATCH_CONFLICT: ReadError = ReadError(
    StatusCode::CONFLICT,
    "duplicate_id",
    "that id already names a different batch",
);
pub(super) const TASKS_BATCH_BATCH_MISSING: ReadError = ReadError(
    StatusCode::NOT_FOUND,
    "batch_not_found",
    "no visible batch of yours has that id",
);
pub(super) const WATCHERS_SCAN_PAGE: usize = 64;
pub(super) const WATCHERS_SYNC_WATCHER: &str = "@sync";
pub(super) const WATCHERS_FORBIDDEN: ReadError = ReadError(
    StatusCode::FORBIDDEN,
    "forbidden",
    "the credential cannot operate the principal's watchers",
);
pub(super) const WATCHERS_NOT_A_PROJECT: ReadError = ReadError(
    StatusCode::FORBIDDEN,
    "not_a_project",
    "a wake path requires an admitted Vercel project",
);
pub(super) const WATCHERS_BAD_WATCHER: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "bad_watcher",
    "invalid watcher name or tail filter",
);
pub(super) const WATCHERS_INVALID: ReadError =
    ReadError(StatusCode::BAD_REQUEST, "invalid_request", "invalid watcher request");
pub(super) const WATCHERS_UNAVAILABLE: ReadError = ReadError(
    StatusCode::SERVICE_UNAVAILABLE,
    "unavailable",
    "watcher queue is unavailable",
);
pub(super) const WRITES_INVALID: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_request",
    "invalid message write parameters",
);
pub(super) const WRITES_FORBIDDEN: ReadError =
    ReadError(StatusCode::FORBIDDEN, "forbidden", "message write is forbidden");
pub(super) const WRITES_REVISION_CONFLICT: ReadError = ReadError(
    StatusCode::CONFLICT,
    "revision_conflict",
    "message changed since the requested revision",
);
pub(super) const WRITES_UNSUPPORTED: ReadError = ReadError(
    StatusCode::NOT_IMPLEMENTED,
    "not_supported",
    "external sync is unavailable for this write",
);

pub(super) const LISTS_INVALID_CHANNEL_CREATION: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_request",
    "invalid channel creation request",
);

pub(super) const CONNECTOR_RECORDS_INVALID: ReadError =
    ReadError(StatusCode::BAD_REQUEST, "invalid_request", "invalid connector import");

pub(super) const CONNECTOR_RECORDS_FORBIDDEN: ReadError =
    ReadError(StatusCode::FORBIDDEN, "forbidden", "connector access is required");

pub(super) const CONNECTOR_RECORDS_UNSUPPORTED: ReadError = ReadError(
    StatusCode::NOT_IMPLEMENTED,
    "not_supported",
    "unsupported connector import",
);

pub(super) const PROVIDER_SOURCES_CONNECTOR_AUTHORIZATION: &str = "x-board-connector-authorization";

pub(super) const PROVIDER_SOURCES_FORBIDDEN: ReadError = ReadError(
    StatusCode::FORBIDDEN,
    "forbidden",
    "provider source access is forbidden",
);

pub(super) const PROVIDER_THREADS_FORBIDDEN: ReadError = ReadError(
    StatusCode::FORBIDDEN,
    "forbidden",
    "provider helper access is forbidden",
);
