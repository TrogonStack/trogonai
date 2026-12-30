/// Why a command does not apply to the task as it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TaskRefusalError {
    #[error("task already exists")]
    AlreadyExists,
    #[error("task was removed and its id cannot be reused")]
    Removed,
    #[error("task not found")]
    NotFound,
    #[error("task is already enabled")]
    AlreadyEnabled,
    #[error("task is already disabled")]
    AlreadyDisabled,
    #[error("task is already bound to that thread")]
    ThreadAlreadyBound,
    #[error("task is disabled")]
    Disabled,
    #[error("another run is active")]
    RunAlreadyActive,
    #[error("the last finished run already used that run id")]
    RunIdAlreadyUsed,
    #[error("that run is not active")]
    RunNotActive,
    #[error("occurrence belongs to a timer the task no longer has")]
    StaleSchedule,
    #[error("occurrence was already started or skipped")]
    OccurrenceConsumed,
    #[error("timer status does not change the task")]
    Unchanged,
}

impl TaskRefusalError {
    /// Stable reason within the task error domain.
    pub const fn reason_code(self) -> &'static str {
        match self {
            Self::AlreadyExists => "TASK_ALREADY_EXISTS",
            Self::Removed => "TASK_REMOVED",
            Self::NotFound => "TASK_NOT_FOUND",
            Self::AlreadyEnabled => "TASK_ALREADY_ENABLED",
            Self::AlreadyDisabled => "TASK_ALREADY_DISABLED",
            Self::ThreadAlreadyBound => "TASK_THREAD_ALREADY_BOUND",
            Self::Disabled => "TASK_DISABLED",
            Self::RunAlreadyActive => "RUN_ALREADY_ACTIVE",
            Self::RunIdAlreadyUsed => "RUN_ID_ALREADY_USED",
            Self::RunNotActive => "RUN_NOT_ACTIVE",
            Self::StaleSchedule => "OCCURRENCE_STALE_SCHEDULE",
            Self::OccurrenceConsumed => "OCCURRENCE_ALREADY_CONSUMED",
            Self::Unchanged => "TIMER_STATUS_UNCHANGED",
        }
    }
}
