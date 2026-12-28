/// Rejected workflow command or event that cannot follow the preceding history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowError {
    #[error("incomplete job scope")]
    InvalidScope,
    #[error("job scope differs from the stream")]
    WrongStream,
    #[error("missing or empty workflow identifier")]
    InvalidId,
    #[error("job plan is invalid")]
    InvalidPlan,
    #[error("job plan contains a dependency cycle")]
    CyclicPlan,
    #[error("job plan references an unknown step or panel")]
    UnknownDependency,
    #[error("job has not been opened")]
    MissingJob,
    #[error("job was already opened")]
    AlreadyOpened,
    #[error("job is cancelled")]
    Cancelled,
    #[error("job is completed")]
    Completed,
    #[error("step is not active")]
    StepInactive,
    #[error("panel is not active")]
    PanelInactive,
    #[error("step is unknown in the admitted plan")]
    UnknownStep,
    #[error("panel is unknown in the admitted plan")]
    UnknownPanel,
    #[error("assignee does not match the stable Agent assignment")]
    WrongAssignee,
    #[error("reviewer is not required for this panel")]
    MismatchedReviewer,
    #[error("prerequisites are not satisfied")]
    PrerequisitesPending,
    #[error("duplicate result conflicts with the accepted one")]
    DuplicateResult,
    #[error("offer or result conflicts with a prior decision")]
    Conflict,
    #[error("job revision changed")]
    StaleRevision,
    #[error("invalid job revision")]
    InvalidRevision,
    #[error("identical command was already applied")]
    Idempotent,
    #[error("invalid workflow snapshot")]
    InvalidSnapshot,
    #[error("workflow history limit reached")]
    HistoryLimit,
}
