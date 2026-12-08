#[derive(Debug, thiserror::Error)]
pub(crate) enum ContentError {
    #[error("destination content collides with the transfer source")]
    Collision,
    #[error("transfer content state changed concurrently")]
    Stale,
    #[error("transfer content has not been prepared")]
    NotPrepared,
    #[error("transfer content append did not settle")]
    Busy,
    #[error("invalid transfer content state")]
    InvalidState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rejection {
    MessageConflict,
    Enrolled,
    IssueCollision,
    ThreadCollision,
    AccessDenied,
    Unreadable,
    Abandoned,
    KeyConflict,
}

impl Rejection {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Enrolled => "enrolled",
            Self::MessageConflict => "message_conflict",
            Self::IssueCollision => "issue_collision",
            Self::ThreadCollision => "thread_collision",
            Self::Unreadable => "unreadable",
            Self::AccessDenied => "access_denied",
            Self::Abandoned => "abandoned",
            Self::KeyConflict => "key_conflict",
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid transfer discovery evidence: {0}")]
pub(super) struct InvalidDiscoveryRecordError(pub(super) String);
