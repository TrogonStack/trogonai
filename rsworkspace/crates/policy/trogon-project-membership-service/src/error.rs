//! What a service operation can answer other than success.

use std::fmt::Display;

use trogon_decider_runtime::{AdmissionError, CommandError, DecisionError, ReplayError, StoreError};
use trogon_project_membership_domain::{
    EstablishProjectMembershipError, GrantProjectRoleError, RevokeProjectRoleError,
};

/// A domain refusal carries a stable code within the membership error domain.
pub trait Refusal: Display {
    fn code(&self) -> &'static str;
}

macro_rules! refusals {
    ($($error:ty),+ $(,)?) => {
        $(impl Refusal for $error {
            fn code(&self) -> &'static str {
                self.reason_code()
            }
        })+
    };
}

refusals!(
    EstablishProjectMembershipError,
    GrantProjectRoleError,
    RevokeProjectRoleError
);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    #[error("{message}")]
    Refused { code: String, message: String },
    #[error("denied: {0}")]
    Denied(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("overloaded: {0}")]
    Overloaded(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("storage: {0}")]
    Storage(String),
    #[error("internal: {0}")]
    Internal(String),
}

impl ServiceError {
    pub fn is_refusal(&self, wanted: &str) -> bool {
        matches!(self, Self::Refused { code, .. } if code == wanted)
    }
}

pub(crate) fn map_command_error<D, Ev, RS, RR, AP, ET, EE, DE>(
    error: CommandError<D, Ev, RS, RR, AP, ET, EE, DE, trogon_project_membership_domain::ProjectMembershipStateView>,
    is_conflict: impl FnOnce(&AP) -> bool,
) -> ServiceError
where
    D: Refusal,
    Ev: Display,
    RS: Display,
    RR: Display,
    AP: Display,
    ET: Display,
    EE: Display,
    DE: Display,
{
    match error {
        CommandError::Decision(DecisionError::Rejected(refusal)) => ServiceError::Refused {
            code: refusal.code().to_owned(),
            message: refusal.to_string(),
        },
        CommandError::Admission(AdmissionError::Unauthorized(error)) => ServiceError::Denied(error.to_string()),
        CommandError::Admission(AdmissionError::Overloaded(error)) => ServiceError::Overloaded(error.to_string()),
        CommandError::Admission(AdmissionError::PreconditionConflict(error)) => {
            ServiceError::Conflict(error.to_string())
        }
        CommandError::Store(StoreError::Append(error)) => {
            let text = error.to_string();
            if is_conflict(&error) {
                ServiceError::Conflict(text)
            } else {
                ServiceError::Storage(text)
            }
        }
        CommandError::Store(StoreError::ReadSnapshot(error)) => ServiceError::Storage(error.to_string()),
        CommandError::Store(StoreError::ReadStream(error)) => ServiceError::Storage(error.to_string()),
        CommandError::Replay(error @ (ReplayError::Decode(_) | ReplayError::Evolve(_))) => {
            ServiceError::Storage(error.to_string())
        }
        other => ServiceError::Internal(other.to_string()),
    }
}
