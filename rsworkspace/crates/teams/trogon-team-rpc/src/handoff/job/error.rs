use trogon_team::WorkflowError;
use trogon_team_nats::WorkflowDispatchError;
use trogon_team_service::TeamServiceError as Error;

pub(super) fn rejected(reason: WorkflowDispatchError) -> Error {
    match reason {
        WorkflowDispatchError::Decide(reason) => decide(reason),
        WorkflowDispatchError::Conflict => Error::Conflict,
        WorkflowDispatchError::HistoryLimit => Error::HistoryLimit,
        WorkflowDispatchError::InvalidHistory => Error::InvalidHistory,
        WorkflowDispatchError::Unavailable => Error::Unavailable,
    }
}

fn decide(reason: WorkflowError) -> Error {
    match reason {
        WorkflowError::MissingJob => Error::NotFound,
        WorkflowError::HistoryLimit => Error::HistoryLimit,
        WorkflowError::WrongAssignee | WorkflowError::MismatchedReviewer | WorkflowError::WrongStream => Error::Denied,
        WorkflowError::AlreadyOpened
        | WorkflowError::Completed
        | WorkflowError::Cancelled
        | WorkflowError::StepInactive
        | WorkflowError::PanelInactive
        | WorkflowError::PrerequisitesPending
        | WorkflowError::DuplicateResult
        | WorkflowError::Conflict
        | WorkflowError::StaleRevision
        | WorkflowError::Idempotent => Error::Conflict,
        WorkflowError::InvalidScope
        | WorkflowError::InvalidId
        | WorkflowError::InvalidPlan
        | WorkflowError::CyclicPlan
        | WorkflowError::UnknownDependency
        | WorkflowError::UnknownStep
        | WorkflowError::UnknownPanel
        | WorkflowError::InvalidRevision
        | WorkflowError::InvalidSnapshot => Error::InvalidInput,
    }
}
