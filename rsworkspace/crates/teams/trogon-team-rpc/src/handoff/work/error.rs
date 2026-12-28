use trogon_team::WorkError;
use trogon_team_nats::WorkDispatchError;
use trogon_team_service::TeamServiceError as Error;

pub(in crate::handoff) fn rejected(reason: WorkDispatchError) -> Error {
    match reason {
        WorkDispatchError::Decide(reason) => decide(reason),
        WorkDispatchError::Conflict => Error::Conflict,
        WorkDispatchError::HistoryLimit => Error::HistoryLimit,
        WorkDispatchError::InvalidHistory => Error::InvalidHistory,
        WorkDispatchError::Unavailable => Error::Unavailable,
    }
}

fn decide(reason: WorkError) -> Error {
    match reason {
        WorkError::MissingWork => Error::NotFound,
        WorkError::WrongCaller
        | WorkError::WrongRole
        | WorkError::MissingCapability
        | WorkError::BudgetExceeded
        | WorkError::WrongStream => Error::Denied,
        WorkError::AlreadyOffered
        | WorkError::AlreadyTerminal
        | WorkError::NotClaimed
        | WorkError::ClaimHeld
        | WorkError::Conflict
        | WorkError::StaleRevision
        | WorkError::StaleFence
        | WorkError::ClaimExpired
        | WorkError::Idempotent => Error::Conflict,
        WorkError::HistoryLimit => Error::HistoryLimit,
        WorkError::InvalidScope
        | WorkError::InvalidId
        | WorkError::InvalidFence
        | WorkError::InvalidExpiry
        | WorkError::InvalidRevision
        | WorkError::MissingEvent
        | WorkError::InvalidSnapshot => Error::InvalidInput,
    }
}
