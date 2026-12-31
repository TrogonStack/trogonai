use std::ops::Deref;

use buffa::{EnumValue, MessageField, ProtoBox};
use chrono::{DateTime, Utc};
use trogon_decider::{Evolve, StateSnapshot};
use trogonai_base_proto::convert::datetime_from_timestamp;
use trogonai_files_proto::imports::{AttemptOutcomeKind, FileImportEventCase, state_v1alpha1 as state, v1alpha1};
use trogonai_files_proto::types_v1alpha1 as types;

use super::domain::{AttemptNumber, ConnectionResourceName, FetchFailureReason, ProviderFileRef, RequesterRef};

/// Replayed state of one `FileImport` stream.
#[repr(transparent)]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileImportState(state::State);

/// What the decider sees of one attempt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum AttemptStatus<'a> {
    /// Open, and no worker has started it.
    Unstarted,
    /// Open, and a worker started it; the sweeper may abandon it after
    /// `deadline`.
    Started {
        deadline: DateTime<Utc>,
    },
    Stored(&'a state::StoredOutcome),
    Failed(&'a state::FailedOutcome),
}

impl AttemptStatus<'_> {
    pub(crate) const fn is_open(&self) -> bool {
        matches!(self, Self::Unstarted | Self::Started { .. })
    }
}

/// A loaded state that no history of valid events can produce, such as a
/// corrupt snapshot. Every variant is a storage fault, never a user error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StateInvariantError {
    #[error("requested file import has no max_bytes")]
    MissingMaxBytes,
    #[error("requested file import has no attempt")]
    NoAttempts,
    #[error("requested file import has no requester")]
    NoRequesters,
    #[error("requested file import has no provider_ref")]
    MissingProviderRef,
    #[error("requested file import has an unreadable provider_ref")]
    UnreadableProviderRef,
    #[error("requested file import has no connection")]
    MissingConnection,
    #[error("attempt {attempt} is recorded where attempt {expected} belongs")]
    AttemptOutOfSequence { attempt: u32, expected: u32 },
    #[error("attempt {attempt} is open but is not the latest attempt")]
    OpenBeforeLatest { attempt: u32 },
    #[error("attempt {attempt} records an outcome with no kind")]
    EmptyOutcome { attempt: u32 },
    #[error("attempt {attempt} was started without an attempt deadline")]
    StartedWithoutDeadline { attempt: u32 },
    #[error("attempt {attempt} has an attempt deadline but was never started")]
    DeadlineWithoutStart { attempt: u32 },
    #[error("attempt {attempt} has an unreadable attempt deadline")]
    UnreadableDeadline { attempt: u32 },
}

impl FileImportState {
    /// Whether a `FileImportRequested` exists on this stream.
    pub fn is_requested(&self) -> bool {
        self.0.file_import_id.is_set()
    }

    pub fn has_requester(&self, requester: &RequesterRef) -> bool {
        self.0.requesters.iter().any(|known| requester.matches(known))
    }

    pub fn has_connection(&self, connection: &ConnectionResourceName) -> bool {
        self.0
            .connection
            .as_option()
            .is_some_and(|known| connection.matches(known))
    }

    /// Checks the invariants every requested import holds, so a corrupt
    /// snapshot is refused before any decision reads it.
    pub(crate) fn check_invariants(&self) -> Result<(), StateInvariantError> {
        if !self.is_requested() {
            return Ok(());
        }
        self.max_bytes()?;
        if self.0.requesters.is_empty() {
            return Err(StateInvariantError::NoRequesters);
        }
        self.provider_ref()?;
        if !self.0.connection.is_set() {
            return Err(StateInvariantError::MissingConnection);
        }
        for (attempt, expected) in self.0.attempts.iter().zip(AttemptNumber::FIRST.get()..) {
            if attempt.number != expected {
                return Err(StateInvariantError::AttemptOutOfSequence {
                    attempt: attempt.number,
                    expected,
                });
            }
        }
        let (latest, earlier) = self.0.attempts.split_last().ok_or(StateInvariantError::NoAttempts)?;
        for attempt in earlier {
            if attempt_status(attempt)?.is_open() {
                return Err(StateInvariantError::OpenBeforeLatest {
                    attempt: attempt.number,
                });
            }
        }
        attempt_status(latest).map(|_| ())
    }

    /// The size cap recorded when the import was requested.
    pub(crate) fn max_bytes(&self) -> Result<u64, StateInvariantError> {
        self.0.max_bytes.ok_or(StateInvariantError::MissingMaxBytes)
    }

    /// The provider file recorded when the import was requested.
    pub(crate) fn provider_ref(&self) -> Result<ProviderFileRef, StateInvariantError> {
        let recorded = self
            .0
            .provider_ref
            .as_option()
            .ok_or(StateInvariantError::MissingProviderRef)?;
        ProviderFileRef::try_from(recorded).map_err(|_| StateInvariantError::UnreadableProviderRef)
    }

    pub(crate) fn latest_attempt(&self) -> Result<&state::Attempt, StateInvariantError> {
        self.0.attempts.last().ok_or(StateInvariantError::NoAttempts)
    }

    pub(crate) fn attempt(&self, number: AttemptNumber) -> Option<&state::Attempt> {
        self.0.attempts.iter().find(|attempt| attempt.number == number.get())
    }

    /// Whether the latest attempt failed with `CONNECTION_UNAVAILABLE`, the one
    /// recorded state in which a command may replace the import's connection
    /// (ADR#0108, section 5).
    pub(crate) fn latest_failed_for_connection(&self) -> Result<bool, StateInvariantError> {
        failed_for_connection(self.latest_attempt()?)
    }
}

/// Whether `attempt` failed with `CONNECTION_UNAVAILABLE`.
fn failed_for_connection(attempt: &state::Attempt) -> Result<bool, StateInvariantError> {
    Ok(matches!(
        attempt_status(attempt)?,
        AttemptStatus::Failed(failed)
            if FetchFailureReason::try_from(&failed.reason) == Ok(FetchFailureReason::ConnectionUnavailable)
    ))
}

/// The typed phase of one recorded attempt. An outcome without a kind, or a
/// start without a readable deadline, is a corrupt state rather than an open
/// attempt.
pub(crate) fn attempt_status(attempt: &state::Attempt) -> Result<AttemptStatus<'_>, StateInvariantError> {
    let number = attempt.number;
    if let Some(outcome) = attempt.outcome.as_option() {
        return match outcome.kind.as_ref() {
            Some(AttemptOutcomeKind::Stored(stored)) => Ok(AttemptStatus::Stored(stored)),
            Some(AttemptOutcomeKind::Failed(failed)) => Ok(AttemptStatus::Failed(failed)),
            None => Err(StateInvariantError::EmptyOutcome { attempt: number }),
        };
    }
    match (attempt.started_at.as_option(), attempt.attempt_deadline.as_option()) {
        (None, None) => Ok(AttemptStatus::Unstarted),
        (Some(_), Some(deadline)) => datetime_from_timestamp(deadline)
            .map(|deadline| AttemptStatus::Started { deadline })
            .map_err(|_| StateInvariantError::UnreadableDeadline { attempt: number }),
        (Some(_), None) => Err(StateInvariantError::StartedWithoutDeadline { attempt: number }),
        (None, Some(_)) => Err(StateInvariantError::DeadlineWithoutStart { attempt: number }),
    }
}

impl Evolve<v1alpha1::FileImportEvent> for FileImportState {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::FileImportEvent) -> Result<Self, Self::Error> {
        evolve(self.0, event).map(Self)
    }
}

impl Deref for FileImportState {
    type Target = state::State;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<state::State> for FileImportState {
    fn from(value: state::State) -> Self {
        Self(value)
    }
}

impl From<FileImportState> for state::State {
    fn from(value: FileImportState) -> Self {
        value.0
    }
}

impl AsRef<state::State> for FileImportState {
    fn as_ref(&self) -> &state::State {
        &self.0
    }
}

impl StateSnapshot for FileImportState {
    type Payload = state::State;
}

/// A stored event that cannot follow the history before it. Every variant is a
/// corrupt or foreign stream, never a user error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error("file import event carries no event case")]
    MissingEvent,
    #[error("file import event is missing {0}")]
    MissingField(&'static str),
    #[error("file import was already requested")]
    AlreadyRequested,
    #[error("file import event arrived before FileImportRequested")]
    NotRequested,
    #[error("file import was derived by an unknown identity version")]
    UnknownIdentityVersion,
    #[error("file import event names another import")]
    ForeignImport,
    #[error("requester is already in the requester set")]
    DuplicateRequester,
    #[error("requester is not in the requester set")]
    UnknownRequester,
    #[error("FileImportConnectionChanged needs a latest attempt that failed with CONNECTION_UNAVAILABLE")]
    ConnectionChangeWithoutConnectionFailure,
    #[error("attempt {attempt} is not the open attempt")]
    AttemptNotOpen { attempt: u32 },
    #[error("attempt {attempt} was already started")]
    AttemptAlreadyStarted { attempt: u32 },
    #[error("FileImportRetried needs a failed latest attempt")]
    RetryWithoutFailure,
    #[error("FileImportRetried opened attempt {attempt}, expected {expected}")]
    RetryOutOfOrder { attempt: u32, expected: u32 },
    #[error(transparent)]
    Invariant(#[from] StateInvariantError),
}

/// The rule a file import id was derived by. Records written before the field existed
/// were derived under V1.
fn recorded_identity_version(
    recorded: Option<&EnumValue<types::FileImportIdentityVersion>>,
) -> Result<types::FileImportIdentityVersion, EvolveError> {
    let Some(recorded) = recorded else {
        return Ok(types::FileImportIdentityVersion::FILE_IMPORT_IDENTITY_VERSION_V1);
    };
    recorded
        .as_known()
        .filter(|version| *version != types::FileImportIdentityVersion::FILE_IMPORT_IDENTITY_VERSION_UNSPECIFIED)
        .ok_or(EvolveError::UnknownIdentityVersion)
}

pub fn evolve(mut state: state::State, event: &v1alpha1::FileImportEvent) -> Result<state::State, EvolveError> {
    let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;

    if let FileImportEventCase::FileImportRequested(requested) = case {
        if state.file_import_id.is_set() {
            return Err(EvolveError::AlreadyRequested);
        }
        state.file_import_id = MessageField::some(required(&requested.file_import_id, "file_import_id")?.clone());
        state.provider_ref = MessageField::some(required(&requested.provider_ref, "provider_ref")?.clone());
        state.location_hint = requested
            .location_hint
            .as_option()
            .cloned()
            .map_or_else(MessageField::none, MessageField::some);
        state.declared = MessageField::some(required(&requested.declared, "declared")?.clone());
        state.connection = MessageField::some(required(&requested.connection, "connection")?.clone());
        state.max_bytes = Some(requested.max_bytes);
        state.identity_version = Some(recorded_identity_version(requested.identity_version.as_ref())?.into());
        state.requesters = vec![required(&requested.requester_ref, "requester_ref")?.clone()];
        state.attempts = vec![state::Attempt {
            number: AttemptNumber::FIRST.get(),
            ..Default::default()
        }];
        return Ok(state);
    }

    let Some(current_id) = state.file_import_id.as_option() else {
        return Err(EvolveError::NotRequested);
    };
    let event_id = match case {
        FileImportEventCase::FileImportRequested(_) => return Err(EvolveError::AlreadyRequested),
        FileImportEventCase::FileImportShared(inner) => &inner.file_import_id,
        FileImportEventCase::FileImportConnectionChanged(inner) => &inner.file_import_id,
        FileImportEventCase::FileImportAttemptStarted(inner) => &inner.file_import_id,
        FileImportEventCase::FileStored(inner) => &inner.file_import_id,
        FileImportEventCase::FileFetchFailed(inner) => &inner.file_import_id,
        FileImportEventCase::FileImportRetried(inner) => &inner.file_import_id,
    };
    if required(event_id, "file_import_id")?.value != current_id.value {
        return Err(EvolveError::ForeignImport);
    }

    match case {
        FileImportEventCase::FileImportRequested(_) => return Err(EvolveError::AlreadyRequested),
        FileImportEventCase::FileImportShared(shared) => {
            let requester = required(&shared.requester_ref, "requester_ref")?;
            if state.requesters.iter().any(|known| known.value == requester.value) {
                return Err(EvolveError::DuplicateRequester);
            }
            state.requesters.push(requester.clone());
        }
        FileImportEventCase::FileImportConnectionChanged(changed) => {
            require_known_requester(&state, required(&changed.requester_ref, "requester_ref")?)?;
            let latest = state.attempts.last().ok_or(StateInvariantError::NoAttempts)?;
            if !failed_for_connection(latest)? {
                return Err(EvolveError::ConnectionChangeWithoutConnectionFailure);
            }
            state.connection = MessageField::some(required(&changed.connection, "connection")?.clone());
        }
        FileImportEventCase::FileImportAttemptStarted(started) => {
            let attempt = open_attempt(&mut state, started.attempt)?;
            if attempt.started_at.is_set() || attempt.attempt_deadline.is_set() {
                return Err(EvolveError::AttemptAlreadyStarted {
                    attempt: started.attempt,
                });
            }
            attempt.started_at = MessageField::some(required(&started.started_at, "started_at")?.clone());
            attempt.attempt_deadline =
                MessageField::some(required(&started.attempt_deadline, "attempt_deadline")?.clone());
        }
        FileImportEventCase::FileStored(stored) => {
            let outcome = state::StoredOutcome {
                claim_check: MessageField::some(required(&stored.claim_check, "claim_check")?.clone()),
                size: stored.size,
                media_type: stored.media_type.clone(),
                stored_at: MessageField::some(required(&stored.stored_at, "stored_at")?.clone()),
            };
            open_attempt(&mut state, stored.attempt)?.outcome = MessageField::some(state::AttemptOutcome {
                kind: Some(AttemptOutcomeKind::Stored(Box::new(outcome))),
            });
        }
        FileImportEventCase::FileFetchFailed(failed) => {
            let outcome = state::FailedOutcome {
                reason: failed.reason,
                retryable: failed.retryable,
                detail: failed.detail.clone(),
                observed_at: failed
                    .observed_at
                    .as_option()
                    .cloned()
                    .map_or_else(MessageField::none, MessageField::some),
                abandonment_cause: failed.abandonment_cause,
            };
            open_attempt(&mut state, failed.attempt)?.outcome = MessageField::some(state::AttemptOutcome {
                kind: Some(AttemptOutcomeKind::Failed(Box::new(outcome))),
            });
        }
        FileImportEventCase::FileImportRetried(retried) => {
            require_known_requester(&state, required(&retried.requester_ref, "requester_ref")?)?;
            let latest = state.attempts.last().ok_or(EvolveError::RetryWithoutFailure)?;
            if !matches!(attempt_status(latest)?, AttemptStatus::Failed(_)) {
                return Err(EvolveError::RetryWithoutFailure);
            }
            let expected = latest.number.checked_add(1).ok_or(EvolveError::RetryOutOfOrder {
                attempt: retried.attempt,
                expected: latest.number,
            })?;
            if retried.attempt != expected {
                return Err(EvolveError::RetryOutOfOrder {
                    attempt: retried.attempt,
                    expected,
                });
            }
            state.attempts.push(state::Attempt {
                number: expected,
                ..Default::default()
            });
        }
    }
    Ok(state)
}

fn require_known_requester(state: &state::State, requester: &types::RequesterRef) -> Result<(), EvolveError> {
    if state.requesters.iter().any(|known| known.value == requester.value) {
        Ok(())
    } else {
        Err(EvolveError::UnknownRequester)
    }
}

fn required<'a, T: Default, P: ProtoBox<T>>(
    field: &'a MessageField<T, P>,
    name: &'static str,
) -> Result<&'a T, EvolveError> {
    field.as_option().ok_or(EvolveError::MissingField(name))
}

/// The open attempt `number` names. Only the latest attempt can be open, since
/// a retry needs the attempt before it closed. Openness is read through
/// [`attempt_status`], the same reading the deciders use.
fn open_attempt(state: &mut state::State, number: u32) -> Result<&mut state::Attempt, EvolveError> {
    let attempt = state
        .attempts
        .last_mut()
        .filter(|attempt| attempt.number == number)
        .ok_or(EvolveError::AttemptNotOpen { attempt: number })?;
    if !attempt_status(attempt)?.is_open() {
        return Err(EvolveError::AttemptNotOpen { attempt: number });
    }
    Ok(attempt)
}

#[cfg(test)]
mod tests;
