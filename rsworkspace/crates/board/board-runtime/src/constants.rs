pub(crate) const WORKFLOW_REPOSITORY_HEADER: &str = "actor-workflow-repository-id";

pub(crate) const VERCEL_OCCURRENCE: &str = "board.schedule.vercel.";

pub(crate) const ORIGINAL_RECORDED_AT: &str = "transfer-original-recorded-at";

/// Times an optimistic Thread write decides again after losing a revision race before it reports
/// the conflict.
pub(crate) const THREAD_WRITE_ATTEMPTS: usize = 16;
