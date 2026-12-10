pub(crate) const WORKFLOW_REPOSITORY_HEADER: &str = "actor-workflow-repository-id";

pub(crate) const VERCEL_OCCURRENCE: &str = "board.schedule.vercel.";

pub(crate) const ORIGINAL_RECORDED_AT: &str = "transfer-original-recorded-at";

/// Each thread subscription is one subject under this scope, keyed by its owner and thread digest.
pub(crate) const SUBSCRIPTIONS_SCOPE: &str = "trogonai.board.v1.events.tenant.subscriptions";
/// Each idempotent request binding is one subject under this scope, keyed by its slot digest.
pub(crate) const REQUESTS_SCOPE: &str = "trogonai.board.v1.events.tenant.requests";
/// Each saved view catalog is one subject under this scope, keyed by its catalog path.
pub(crate) const VIEWS_SCOPE: &str = "trogonai.board.v1.events.tenant.views";
/// Each direct attachment upload is one subject under this scope, keyed by its board and attachment id.
pub(crate) const UPLOADS_SCOPE: &str = "trogonai.board.v1.events.tenant.uploads";
/// Retired buckets that held state before their event streams. Read only for backfill.
pub(crate) const LEGACY_FORMS_BUCKET: &str = "board-issue-forms";
pub(crate) const LEGACY_SUBSCRIPTIONS_BUCKET: &str = "board-subscriptions";
pub(crate) const LEGACY_REQUESTS_BUCKET: &str = "board-requests";
pub(crate) const LEGACY_VIEWS_BUCKET: &str = "board-issue-views";
pub(crate) const LEGACY_UPLOADS_BUCKET: &str = "board-attachment-uploads";
/// Longest keyed stream aggregate key, in bytes.
pub(crate) const KEYED_STREAM_KEY_LIMIT: usize = 256;

/// Times an optimistic Thread write decides again after losing a revision race before it reports
/// the conflict.
pub(crate) const THREAD_WRITE_ATTEMPTS: usize = 16;

/// Connectors register sync keys under this platform name when their copies are Slack messages.
pub(crate) const SLACK_SYNC_PLATFORM: &str = "slack";
