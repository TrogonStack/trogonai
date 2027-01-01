//! What a service operation can answer other than success.

use std::convert::Infallible;
use std::fmt::Display;

use trogon_agent_vault_domain::attempt::{
    ClaimVaultUseAttemptError, CompleteUseError, RequestVaultItemUseError, VaultUseAttemptTerminalReason,
};
use trogon_agent_vault_domain::evidence::EvidenceError;
use trogon_agent_vault_domain::grant::{GrantVaultUseError, RevokeVaultUseGrantError};
use trogon_agent_vault_domain::item::{AddItemError, ItemCommandError, VaultItemTerminalReason};
use trogon_agent_vault_domain::vault::{
    AdmitVaultItemError, CloseAgentVaultError, OpenAgentVaultError, ReleaseVaultItemError,
};
use trogon_decider_runtime::{AdmissionError, CommandError, DecisionError, ReplayError, StoreError, Terminal};

/// A domain refusal carries a stable code within the Agent Vault error domain.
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
    AddItemError,
    ItemCommandError,
    CompleteUseError,
    ClaimVaultUseAttemptError,
    RequestVaultItemUseError,
    GrantVaultUseError,
    RevokeVaultUseGrantError,
    OpenAgentVaultError,
    AdmitVaultItemError,
    ReleaseVaultItemError,
    CloseAgentVaultError,
    EvidenceError,
);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    /// The domain refused the command; `code` is its stable reason.
    #[error("{message}")]
    Refused { code: String, message: String },
    /// The principal may not send this command or read this view.
    #[error("denied: {0}")]
    Denied(String),
    /// The request could not be read as a command.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("not found: {0}")]
    NotFound(String),
    /// The command was shed before any work began.
    #[error("overloaded: {0}")]
    Overloaded(String),
    /// Concurrent writers kept winning the stream; a retry may succeed.
    #[error("conflict: {0}")]
    Conflict(String),
    /// A store, secret store or processor failed; a retry may succeed.
    #[error("storage: {0}")]
    Storage(String),
    #[error("internal: {0}")]
    Internal(String),
}

impl ServiceError {
    pub fn refused(refusal: &dyn Refusal) -> Self {
        Self::Refused {
            code: refusal.code().to_owned(),
            message: refusal.to_string(),
        }
    }

    pub fn refused_code(code: &str, message: impl Into<String>) -> Self {
        Self::Refused {
            code: code.to_owned(),
            message: message.into(),
        }
    }

    pub fn is_refusal(&self, wanted: &str) -> bool {
        matches!(self, Self::Refused { code, .. } if code == wanted)
    }
}

impl From<&EvidenceError> for ServiceError {
    fn from(error: &EvidenceError) -> Self {
        Self::refused(error)
    }
}

impl From<Infallible> for ServiceError {
    fn from(never: Infallible) -> Self {
        match never {}
    }
}

impl From<VaultUseAttemptTerminalReason> for ServiceError {
    fn from(reason: VaultUseAttemptTerminalReason) -> Self {
        Self::refused_code(
            "ATTEMPT_ALREADY_COMPLETED",
            format!("attempt already completed ({reason:?})"),
        )
    }
}

impl From<VaultItemTerminalReason> for ServiceError {
    fn from(reason: VaultItemTerminalReason) -> Self {
        match reason {
            VaultItemTerminalReason::Destroyed => Self::refused_code("ITEM_WRONG_LIFECYCLE", "item is destroyed"),
        }
    }
}

pub(crate) fn map_command_error<D, Ev, RS, RR, AP, ET, EE, DE, State, RestoreError>(
    error: CommandError<D, Ev, RS, RR, AP, ET, EE, DE, State, RestoreError>,
    is_conflict: impl FnOnce(&AP) -> bool,
) -> ServiceError
where
    D: Refusal,
    State: Terminal,
    State::Reason: Into<ServiceError>,
    Ev: Display,
    RS: Display,
    RR: Display,
    AP: Display,
    ET: Display,
    EE: Display,
    DE: Display,
    RestoreError: Display,
{
    match error {
        CommandError::Decision(DecisionError::Terminal { reason, .. }) => reason.into(),
        CommandError::Decision(DecisionError::Rejected(refusal)) => ServiceError::refused(&refusal),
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
        CommandError::Replay(
            error @ (ReplayError::Decode(_) | ReplayError::InvalidSnapshot(_) | ReplayError::Evolve(_)),
        ) => ServiceError::Storage(error.to_string()),
        other => ServiceError::Internal(other.to_string()),
    }
}
