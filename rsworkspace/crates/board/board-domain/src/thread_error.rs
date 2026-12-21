use crate::task::TaskError;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ThreadError {
    #[error("a workload identity is required for this handoff")]
    WorkloadRequired,
    #[error("thread is fenced for issue transfer")]
    TransferFenced,
    #[error("thread is enrolled in the worker queue")]
    Enrolled,
    #[error("conversation is locked")]
    Locked,
    #[error("thread already exists")]
    ThreadExists,
    #[error("thread does not exist")]
    NoThread,
    #[error("message does not exist")]
    NoMessage,
    #[error("message identifier is already used")]
    MessageExists,
    #[error("message has been deleted")]
    Deleted,
    #[error("message revision differs from the requested revision")]
    RevisionConflict,
    #[error("message revision limit reached")]
    RevisionOverflow,
    #[error("the latest message differs from the reply anchor")]
    ReplyConflict,
    #[error("label compare-and-set failed: {0}")]
    LabelConflict(String),
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("idempotency key was already used for a different command")]
    KeyConflict,
    #[error("command already applied at message {message_id}, revision {revision}")]
    AlreadyApplied { message_id: String, revision: u64 },
    #[error("command produced no change")]
    NoChange,
    #[error("attachment is no longer held")]
    AttachmentGone,
    #[error("attachment outcome is stale")]
    AttachmentStale,
    #[error("attachment already holds this outcome")]
    AttachmentAlreadyHeld,
    #[error("attachment cannot be retried")]
    AttachmentNotRetryable,
    #[error("thread is not a task")]
    NoTask,
    #[error(transparent)]
    Task(#[from] TaskError),
}
