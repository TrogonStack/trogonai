//! Pure issue/withdraw history for one authoritative executor registration.
//!
//! Commands carry the complete trusted registration rather than allowing a
//! caller to patch individual fields. This keeps the event and the replayed
//! owner snapshot exactly aligned with the registration facts that were
//! authorized.

use trogon_decider::{Decider, Decision, Evolve, WritePrecondition};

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
    pub stream_id: String,
    pub expected_revision: u64,
    pub registration: AuthoritativeExecutorRegistration,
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

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        validate_registration(&command.registration)?;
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
    pub stream_id: String,
    pub expected_revision: u64,
    pub registration: AuthoritativeExecutorRegistration,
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

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let current = match state {
            ExecutorRegistrationState::Missing => return Err(ExecutorRegistrationCommandError::Missing),
            ExecutorRegistrationState::Withdrawn(_) => {
                return Err(ExecutorRegistrationCommandError::AlreadyWithdrawn);
            }
            ExecutorRegistrationState::Live(current) => current,
        };
        validate_registration(&command.registration)?;
        require_stream_scope(state, &command.registration)?;
        require_expected_revision(state, command.expected_revision)?;
        if command.registration != *current {
            return Err(ExecutorRegistrationCommandError::ConflictingLiveRegistration);
        }
        Ok(Decision::event(ExecutorRegistrationEvent::Withdrawn(current.clone())))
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
                Ok(Self::Withdrawn(registration.clone()))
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
mod tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use nkeys::{KeyPair, XKey};
    use trogon_decider::testing::TestCase;
    use trogonai_proto::connections::types::v1alpha1::PrincipalId;
    use trogonai_proto::hierarchy::v1alpha1::NodeId;
    use trogonai_proto::projects::projects::v1alpha1::ProjectId;

    use super::*;
    use crate::{RequesterXkey, TenantAccount};

    const NOW_SECS: u64 = 1_000_000;

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(NOW_SECS)
    }

    fn tenant_account() -> TenantAccount {
        TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant account")
    }

    fn requester_xkey() -> RequesterXkey {
        RequesterXkey::parse(&XKey::new().public_key()).expect("requester xkey")
    }

    fn registration() -> AuthoritativeExecutorRegistration {
        AuthoritativeExecutorRegistration {
            tenant_id: NodeId {
                value: "tenant-node".to_owned(),
            },
            tenant_account: tenant_account(),
            principal_id: PrincipalId {
                value: "relay".to_owned(),
            },
            registration_revision: 7,
            recovery_fence: 11,
            reply_xkey: requester_xkey(),
            project_scope: ExecutorProjectScope::Only(vec![ProjectId {
                value: "execution".to_owned(),
            }]),
            issued_at: now() - Duration::from_secs(10),
            expires_at: now() + Duration::from_secs(300),
        }
    }

    fn issue(registration: AuthoritativeExecutorRegistration) -> IssueExecutorRegistration {
        IssueExecutorRegistration {
            stream_id: "executor-registration/tenant-node/relay".to_owned(),
            expected_revision: 0,
            registration,
        }
    }

    fn withdraw(
        expected_revision: u64,
        registration: AuthoritativeExecutorRegistration,
    ) -> WithdrawExecutorRegistration {
        WithdrawExecutorRegistration {
            stream_id: "executor-registration/tenant-node/relay".to_owned(),
            expected_revision,
            registration,
        }
    }

    fn issued(registration: &AuthoritativeExecutorRegistration) -> [ExecutorRegistrationEvent; 1] {
        [ExecutorRegistrationEvent::Issued(registration.clone())]
    }

    #[test]
    fn issue_preserves_every_trusted_registration_fact() {
        let registration = registration();
        TestCase::<IssueExecutorRegistration>::default()
            .given_no_history()
            .when(issue(registration.clone()))
            .then(issued(&registration))
            .then_state(ExecutorRegistrationState::Live(registration));
    }

    #[test]
    fn issue_rejects_a_conflicting_live_registration_without_an_append() {
        let live = registration();
        let mut conflicting = live.clone();
        conflicting.reply_xkey = requester_xkey();
        conflicting.expires_at += Duration::from_secs(1);
        let mut command = issue(conflicting);
        command.expected_revision = live.registration_revision;

        TestCase::<IssueExecutorRegistration>::default()
            .given(issued(&live))
            .when(command)
            .then_error(ExecutorRegistrationCommandError::ConflictingLiveRegistration);
    }

    #[test]
    fn issue_rejects_a_stale_expected_revision_without_an_append() {
        let live = registration();
        let mut renewal = live.clone();
        renewal.registration_revision += 1;
        let mut command = issue(renewal);
        command.expected_revision = live.registration_revision - 1;

        TestCase::<IssueExecutorRegistration>::default()
            .given(issued(&live))
            .when(command)
            .then_error(ExecutorRegistrationCommandError::StaleExpectedRevision {
                expected: live.registration_revision - 1,
                actual: live.registration_revision,
            });
    }

    #[test]
    fn issue_renews_a_live_registration_only_after_the_expected_revision() {
        let live = registration();
        let mut renewal = live.clone();
        renewal.registration_revision += 1;
        renewal.recovery_fence += 1;
        renewal.reply_xkey = requester_xkey();
        renewal.expires_at += Duration::from_secs(300);
        let mut command = issue(renewal.clone());
        command.expected_revision = live.registration_revision;

        TestCase::<IssueExecutorRegistration>::default()
            .given(issued(&live))
            .when(command)
            .then(issued(&renewal))
            .then_state(ExecutorRegistrationState::Live(renewal));
    }

    #[test]
    fn withdraw_preserves_the_exact_live_registration() {
        let live = registration();
        TestCase::<WithdrawExecutorRegistration>::default()
            .given(issued(&live))
            .when(withdraw(live.registration_revision, live.clone()))
            .then([ExecutorRegistrationEvent::Withdrawn(live.clone())])
            .then_state(ExecutorRegistrationState::Withdrawn(live));
    }

    #[test]
    fn withdraw_rejects_a_stale_expected_revision_without_an_append() {
        let live = registration();
        let command = withdraw(live.registration_revision - 1, live.clone());

        TestCase::<WithdrawExecutorRegistration>::default()
            .given(issued(&live))
            .when(command)
            .then_error(ExecutorRegistrationCommandError::StaleExpectedRevision {
                expected: live.registration_revision - 1,
                actual: live.registration_revision,
            });
    }

    #[test]
    fn withdraw_rejects_different_live_facts_without_an_append() {
        let live = registration();
        let mut changed = live.clone();
        changed.expires_at += Duration::from_secs(1);
        let command = withdraw(live.registration_revision, changed);

        TestCase::<WithdrawExecutorRegistration>::default()
            .given(issued(&live))
            .when(command)
            .then_error(ExecutorRegistrationCommandError::ConflictingLiveRegistration);
    }

    #[test]
    fn a_withdrawn_registration_can_only_be_replaced_by_a_newer_revision() {
        let live = registration();
        let withdrawn = [
            ExecutorRegistrationEvent::Issued(live.clone()),
            ExecutorRegistrationEvent::Withdrawn(live.clone()),
        ];
        let stale = issue(live.clone());
        TestCase::<IssueExecutorRegistration>::default()
            .given(withdrawn.clone())
            .when(stale)
            .then_error(ExecutorRegistrationCommandError::StaleExpectedRevision {
                expected: 0,
                actual: live.registration_revision,
            });

        let mut same_revision = issue(live.clone());
        same_revision.expected_revision = live.registration_revision;
        TestCase::<IssueExecutorRegistration>::default()
            .given(withdrawn.clone())
            .when(same_revision)
            .then_error(ExecutorRegistrationCommandError::RevisionNotAdvanced);

        let mut replacement = live.clone();
        replacement.registration_revision += 1;
        replacement.recovery_fence += 1;
        replacement.reply_xkey = requester_xkey();
        let mut command = issue(replacement.clone());
        command.expected_revision = live.registration_revision;
        TestCase::<IssueExecutorRegistration>::default()
            .given(withdrawn)
            .when(command)
            .then(issued(&replacement))
            .then_state(ExecutorRegistrationState::Live(replacement));
    }

    #[test]
    fn replay_rejects_a_withdraw_event_for_different_facts() {
        let live = registration();
        let mut changed = live.clone();
        changed.recovery_fence += 1;

        assert_eq!(
            ExecutorRegistrationState::Live(live)
                .evolve(&ExecutorRegistrationEvent::Withdrawn(changed))
                .err(),
            Some(ExecutorRegistrationEvolveError::ScopeMismatch)
        );
    }

    #[test]
    fn restore_fence_cannot_move_backwards() {
        let live = registration();
        let mut renewal = live.clone();
        renewal.registration_revision += 1;
        renewal.recovery_fence -= 1;
        let mut command = issue(renewal);
        command.expected_revision = live.registration_revision;

        TestCase::<IssueExecutorRegistration>::default()
            .given(issued(&live))
            .when(command)
            .then_error(ExecutorRegistrationCommandError::RestoreFenceRegression);
    }
}
