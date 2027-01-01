//! Pure issue/withdraw history for one authoritative executor registration.
//!
//! Commands carry the complete trusted registration rather than allowing a
//! caller to patch individual fields. This keeps the event and the replayed
//! owner snapshot exactly aligned with the registration facts that were
//! authorized.

use std::convert::Infallible;

use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};

use super::{AuthoritativeExecutorRegistration, ExecutorProjectScope, ExecutorRegistrationKey};

/// The durable events for one executor registration stream.
#[derive(Clone, Debug, PartialEq)]
pub enum ExecutorRegistrationEvent {
    Issued(AuthoritativeExecutorRegistration),
    Withdrawn(AuthoritativeExecutorRegistration),
}

impl ExecutorRegistrationEvent {
    pub fn registration(&self) -> &AuthoritativeExecutorRegistration {
        match self {
            Self::Issued(registration) | Self::Withdrawn(registration) => registration,
        }
    }

    pub fn key(&self) -> ExecutorRegistrationKey {
        registration_key(self.registration())
    }
}

/// The folded state of one executor registration stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ExecutorRegistrationState {
    #[default]
    Missing,
    Live(AuthoritativeExecutorRegistration),
    Withdrawn(AuthoritativeExecutorRegistration),
}

impl ExecutorRegistrationState {
    /// Returns the registration that an owner may currently serve.
    pub fn current(&self) -> Option<&AuthoritativeExecutorRegistration> {
        match self {
            Self::Live(registration) => Some(registration),
            Self::Missing | Self::Withdrawn(_) => None,
        }
    }

    /// Returns the live or last withdrawn registration retained by history.
    pub fn registration(&self) -> Option<&AuthoritativeExecutorRegistration> {
        match self {
            Self::Missing => None,
            Self::Live(registration) | Self::Withdrawn(registration) => Some(registration),
        }
    }

    pub fn registration_revision(&self) -> u64 {
        self.registration()
            .map_or(0, |registration| registration.registration_revision)
    }
}

/// Why an executor registration event cannot be folded.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ExecutorRegistrationEvolveError {
    #[error("the executor registration stream has no issue event")]
    MissingGenesis,
    #[error("the executor registration is already withdrawn")]
    AlreadyWithdrawn,
    #[error("the event names a different executor registration")]
    ScopeMismatch,
    #[error("the registration does not advance the current revision")]
    RevisionNotAdvanced,
    #[error("the registration moves the restore fence backwards")]
    RestoreFenceRegression,
    #[error("the executor registration is invalid")]
    InvalidRegistration,
}

/// Why an issue or withdraw command cannot be decided.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ExecutorRegistrationCommandError {
    #[error("the executor registration does not exist")]
    Missing,
    #[error("the executor registration is already live")]
    AlreadyLive,
    #[error("the executor registration is already withdrawn")]
    AlreadyWithdrawn,
    #[error("the command names a different executor registration")]
    ScopeMismatch,
    #[error("the live registration conflicts with the requested registration")]
    ConflictingLiveRegistration,
    #[error("expected registration revision {expected}, but current revision is {actual}")]
    StaleExpectedRevision { expected: u64, actual: u64 },
    #[error("the registration does not advance the current revision")]
    RevisionNotAdvanced,
    #[error("the registration moves the restore fence backwards")]
    RestoreFenceRegression,
    #[error("the executor registration is invalid")]
    InvalidRegistration,
}

/// Issues or renews the complete authoritative registration.
#[derive(Clone, Debug, PartialEq)]
pub struct IssueExecutorRegistration {
    stream_id: String,
    expected_revision: u64,
    registration: AuthoritativeExecutorRegistration,
}

impl IssueExecutorRegistration {
    pub fn new(
        stream_id: String,
        expected_revision: u64,
        registration: AuthoritativeExecutorRegistration,
    ) -> Result<Self, ExecutorRegistrationCommandError> {
        validate_registration(&registration)?;
        Ok(Self {
            stream_id,
            expected_revision,
            registration,
        })
    }
}

impl Decider for IssueExecutorRegistration {
    type StreamId = str;
    type State = ExecutorRegistrationState;
    type Event = ExecutorRegistrationEvent;
    type DecideError = ExecutorRegistrationCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        require_stream_scope(state, &command.registration)?;
        require_expected_revision(state, command.expected_revision)?;

        match state {
            ExecutorRegistrationState::Missing => Ok(Decision::event(ExecutorRegistrationEvent::Issued(
                command.registration.clone(),
            ))),
            ExecutorRegistrationState::Live(current) => {
                if command.registration.registration_revision == current.registration_revision {
                    return Err(if command.registration == *current {
                        ExecutorRegistrationCommandError::AlreadyLive
                    } else {
                        ExecutorRegistrationCommandError::ConflictingLiveRegistration
                    });
                }
                require_advance(current, &command.registration)?;
                Ok(Decision::event(ExecutorRegistrationEvent::Issued(
                    command.registration.clone(),
                )))
            }
            ExecutorRegistrationState::Withdrawn(previous) => {
                require_advance(previous, &command.registration)?;
                Ok(Decision::event(ExecutorRegistrationEvent::Issued(
                    command.registration.clone(),
                )))
            }
        }
    }
}

/// Withdraws the exact live registration observed by the caller.
#[derive(Clone, Debug, PartialEq)]
pub struct WithdrawExecutorRegistration {
    stream_id: String,
    expected_revision: u64,
    registration: AuthoritativeExecutorRegistration,
}

impl WithdrawExecutorRegistration {
    pub fn new(
        stream_id: String,
        expected_revision: u64,
        registration: AuthoritativeExecutorRegistration,
    ) -> Result<Self, ExecutorRegistrationCommandError> {
        validate_registration(&registration)?;
        Ok(Self {
            stream_id,
            expected_revision,
            registration,
        })
    }
}

impl Decider for WithdrawExecutorRegistration {
    type StreamId = str;
    type State = ExecutorRegistrationState;
    type Event = ExecutorRegistrationEvent;
    type DecideError = ExecutorRegistrationCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let current = match state {
            ExecutorRegistrationState::Missing => return Err(ExecutorRegistrationCommandError::Missing),
            ExecutorRegistrationState::Withdrawn(_) => {
                return Err(ExecutorRegistrationCommandError::AlreadyWithdrawn);
            }
            ExecutorRegistrationState::Live(current) => current,
        };
        require_stream_scope(state, &command.registration)?;
        require_expected_revision(state, command.expected_revision)?;
        if command.registration != *current {
            return Err(ExecutorRegistrationCommandError::ConflictingLiveRegistration);
        }
        Ok(Decision::event(ExecutorRegistrationEvent::Withdrawn(current.clone())))
    }
}

impl Terminal for ExecutorRegistrationState {
    type Outcome = Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        // A withdrawn registration can be reissued at a higher revision.
        None
    }
}

impl Evolve<ExecutorRegistrationEvent> for ExecutorRegistrationState {
    type Error = ExecutorRegistrationEvolveError;

    fn evolve(self, event: &ExecutorRegistrationEvent) -> Result<Self, Self::Error> {
        match (self, event) {
            (Self::Missing, ExecutorRegistrationEvent::Issued(registration)) => {
                validate_registration(registration).map_err(|_| Self::Error::InvalidRegistration)?;
                Ok(Self::Live(registration.clone()))
            }
            (Self::Missing, ExecutorRegistrationEvent::Withdrawn(_)) => Err(Self::Error::MissingGenesis),
            (Self::Live(current) | Self::Withdrawn(current), ExecutorRegistrationEvent::Issued(registration)) => {
                validate_registration(registration).map_err(|_| Self::Error::InvalidRegistration)?;
                require_event_scope(&current, registration)?;
                require_event_advance(&current, registration)?;
                Ok(Self::Live(registration.clone()))
            }
            (Self::Live(current), ExecutorRegistrationEvent::Withdrawn(registration)) => {
                if current != *registration {
                    return Err(Self::Error::ScopeMismatch);
                }
                Ok(Self::Withdrawn(current))
            }
            (Self::Withdrawn(_), ExecutorRegistrationEvent::Withdrawn(_)) => Err(Self::Error::AlreadyWithdrawn),
        }
    }
}

fn registration_key(registration: &AuthoritativeExecutorRegistration) -> ExecutorRegistrationKey {
    ExecutorRegistrationKey {
        tenant_id: registration.tenant_id.clone(),
        principal_id: registration.principal_id.clone(),
    }
}

fn validate_registration(
    registration: &AuthoritativeExecutorRegistration,
) -> Result<(), ExecutorRegistrationCommandError> {
    if registration.tenant_id.value.is_empty()
        || registration.principal_id.value.is_empty()
        || registration.registration_revision == 0
        || registration.recovery_fence == 0
        || registration.issued_at >= registration.expires_at
    {
        return Err(ExecutorRegistrationCommandError::InvalidRegistration);
    }
    if let ExecutorProjectScope::Only(projects) = &registration.project_scope {
        let mut unique = std::collections::BTreeSet::new();
        if projects.is_empty()
            || projects
                .iter()
                .any(|project| project.value.is_empty() || !unique.insert(&project.value))
        {
            return Err(ExecutorRegistrationCommandError::InvalidRegistration);
        }
    }
    Ok(())
}

fn require_stream_scope(
    state: &ExecutorRegistrationState,
    registration: &AuthoritativeExecutorRegistration,
) -> Result<(), ExecutorRegistrationCommandError> {
    if let Some(current) = state.registration()
        && (current.tenant_id != registration.tenant_id
            || current.principal_id != registration.principal_id
            || current.tenant_account != registration.tenant_account)
    {
        return Err(ExecutorRegistrationCommandError::ScopeMismatch);
    }
    Ok(())
}

fn require_expected_revision(
    state: &ExecutorRegistrationState,
    expected: u64,
) -> Result<(), ExecutorRegistrationCommandError> {
    let actual = state.registration_revision();
    if expected != actual {
        return Err(ExecutorRegistrationCommandError::StaleExpectedRevision { expected, actual });
    }
    Ok(())
}

fn require_advance(
    current: &AuthoritativeExecutorRegistration,
    candidate: &AuthoritativeExecutorRegistration,
) -> Result<(), ExecutorRegistrationCommandError> {
    if candidate.registration_revision <= current.registration_revision {
        return Err(ExecutorRegistrationCommandError::RevisionNotAdvanced);
    }
    if candidate.recovery_fence < current.recovery_fence {
        return Err(ExecutorRegistrationCommandError::RestoreFenceRegression);
    }
    Ok(())
}

fn require_event_scope(
    current: &AuthoritativeExecutorRegistration,
    candidate: &AuthoritativeExecutorRegistration,
) -> Result<(), ExecutorRegistrationEvolveError> {
    if current.tenant_id != candidate.tenant_id
        || current.principal_id != candidate.principal_id
        || current.tenant_account != candidate.tenant_account
    {
        return Err(ExecutorRegistrationEvolveError::ScopeMismatch);
    }
    Ok(())
}

fn require_event_advance(
    current: &AuthoritativeExecutorRegistration,
    candidate: &AuthoritativeExecutorRegistration,
) -> Result<(), ExecutorRegistrationEvolveError> {
    if candidate.registration_revision <= current.registration_revision {
        return Err(ExecutorRegistrationEvolveError::RevisionNotAdvanced);
    }
    if candidate.recovery_fence < current.recovery_fence {
        return Err(ExecutorRegistrationEvolveError::RestoreFenceRegression);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
