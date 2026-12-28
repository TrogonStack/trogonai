use trogon_decider_runtime::{Decider, Decision, WritePrecondition};

use super::PendingRoleError;
use super::aggregate::PendingRoleAggregate;
use super::constants::MIN_ATTEMPT_GAP_MS;
use super::event::{
    PendingRoleAccepted, PendingRoleAttempted, PendingRoleEnqueued, PendingRoleEvent, PendingRoleExpired,
    PendingRoleRequestWire,
};
use super::stream_id::PendingRoleStreamId;
use super::types::{PendingRoleRequest, PendingRoleStatus};

/// Enqueues one pending private-role request onto an empty stream.
pub(crate) struct EnqueuePendingRole {
    stream: PendingRoleStreamId,
    request: PendingRoleRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EnqueuePendingRoleError {
    #[error(transparent)]
    Pending(#[from] PendingRoleError),
    /// The durable request for this key is already present with matching terms.
    #[error("pending role request already enqueued")]
    AlreadyApplied,
}

impl EnqueuePendingRole {
    pub(crate) fn new(stream: PendingRoleStreamId, request: PendingRoleRequest) -> Result<Self, PendingRoleError> {
        request.validate()?;
        Ok(Self { stream, request })
    }

    pub(crate) fn request(&self) -> &PendingRoleRequest {
        &self.request
    }
}

impl Decider for EnqueuePendingRole {
    type StreamId = PendingRoleStreamId;
    type State = PendingRoleAggregate;
    type Event = PendingRoleEvent;
    type DecideError = EnqueuePendingRoleError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &PendingRoleAggregate, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if let Some(existing) = state.view() {
            if existing.request.same_terms(&command.request) {
                return Err(EnqueuePendingRoleError::AlreadyApplied);
            }
            return Err(PendingRoleError::Conflict.into());
        }
        if state.revision != 0 {
            return Err(PendingRoleError::InvalidHistory.into());
        }
        Ok(Decision::event(PendingRoleEvent::Enqueued(PendingRoleEnqueued {
            revision: 1,
            request: PendingRoleRequestWire::from_request(&command.request),
        })))
    }
}

/// Records one delivery attempt against a pending request.
pub(crate) struct AttemptPendingRole {
    stream: PendingRoleStreamId,
    expected_revision: u64,
    now_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AttemptPendingRoleError {
    #[error(transparent)]
    Pending(#[from] PendingRoleError),
}

impl AttemptPendingRole {
    pub(crate) fn new(
        stream: PendingRoleStreamId,
        expected_revision: u64,
        now_ms: u64,
    ) -> Result<Self, PendingRoleError> {
        if expected_revision == 0 || now_ms == 0 {
            return Err(PendingRoleError::Invalid);
        }
        Ok(Self {
            stream,
            expected_revision,
            now_ms,
        })
    }
}

impl Decider for AttemptPendingRole {
    type StreamId = PendingRoleStreamId;
    type State = PendingRoleAggregate;
    type Event = PendingRoleEvent;
    type DecideError = AttemptPendingRoleError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &PendingRoleAggregate, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let view = state.view().ok_or(PendingRoleError::Invalid)?;
        if !matches!(view.status, PendingRoleStatus::Pending) {
            return Err(PendingRoleError::Invalid.into());
        }
        if view.revision != command.expected_revision {
            return Err(PendingRoleError::Conflict.into());
        }
        if command.now_ms < view.next_attempt_ms || command.now_ms >= view.request.expires_at_ms {
            return Err(PendingRoleError::Invalid.into());
        }
        if view.exhausted() {
            return Err(PendingRoleError::Invalid.into());
        }
        let attempts = view.attempts.checked_add(1).ok_or(PendingRoleError::Invalid)?;
        let next_attempt_ms = command
            .now_ms
            .checked_add(MIN_ATTEMPT_GAP_MS)
            .ok_or(PendingRoleError::Invalid)?;
        let revision = view.revision.checked_add(1).ok_or(PendingRoleError::Invalid)?;
        Ok(Decision::event(PendingRoleEvent::Attempted(PendingRoleAttempted {
            revision,
            attempts,
            next_attempt_ms,
        })))
    }
}

/// Marks a pending request accepted with the durable message id.
pub(crate) struct AcceptPendingRole {
    stream: PendingRoleStreamId,
    expected_revision: u64,
    message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AcceptPendingRoleError {
    #[error(transparent)]
    Pending(#[from] PendingRoleError),
}

impl AcceptPendingRole {
    pub(crate) fn new(
        stream: PendingRoleStreamId,
        expected_revision: u64,
        message_id: &str,
    ) -> Result<Self, PendingRoleError> {
        if expected_revision == 0
            || message_id.trim().is_empty()
            || message_id.trim() != message_id
            || message_id.len() > super::constants::MAX_ID_LEN
            || message_id.chars().any(char::is_control)
        {
            return Err(PendingRoleError::Invalid);
        }
        Ok(Self {
            stream,
            expected_revision,
            message_id: message_id.to_owned(),
        })
    }
}

impl Decider for AcceptPendingRole {
    type StreamId = PendingRoleStreamId;
    type State = PendingRoleAggregate;
    type Event = PendingRoleEvent;
    type DecideError = AcceptPendingRoleError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &PendingRoleAggregate, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let view = state.view().ok_or(PendingRoleError::Invalid)?;
        if !matches!(view.status, PendingRoleStatus::Pending) {
            return Err(PendingRoleError::Invalid.into());
        }
        if view.revision != command.expected_revision {
            return Err(PendingRoleError::Conflict.into());
        }
        let revision = view.revision.checked_add(1).ok_or(PendingRoleError::Invalid)?;
        Ok(Decision::event(PendingRoleEvent::Accepted(PendingRoleAccepted {
            revision,
            message_id: command.message_id.clone(),
        })))
    }
}

/// Expires a pending request that is due or attempt-exhausted.
pub(crate) struct ExpirePendingRole {
    stream: PendingRoleStreamId,
    expected_revision: u64,
    now_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ExpirePendingRoleError {
    #[error(transparent)]
    Pending(#[from] PendingRoleError),
}

impl ExpirePendingRole {
    pub(crate) fn new(
        stream: PendingRoleStreamId,
        expected_revision: u64,
        now_ms: u64,
    ) -> Result<Self, PendingRoleError> {
        if expected_revision == 0 || now_ms == 0 {
            return Err(PendingRoleError::Invalid);
        }
        Ok(Self {
            stream,
            expected_revision,
            now_ms,
        })
    }
}

impl Decider for ExpirePendingRole {
    type StreamId = PendingRoleStreamId;
    type State = PendingRoleAggregate;
    type Event = PendingRoleEvent;
    type DecideError = ExpirePendingRoleError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &PendingRoleAggregate, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let view = state.view().ok_or(PendingRoleError::Invalid)?;
        if !matches!(view.status, PendingRoleStatus::Pending) {
            return Err(PendingRoleError::Invalid.into());
        }
        if view.revision != command.expected_revision {
            return Err(PendingRoleError::Conflict.into());
        }
        let due = command.now_ms >= view.request.expires_at_ms;
        let exhausted = view.exhausted();
        if !due && !exhausted {
            return Err(PendingRoleError::Invalid.into());
        }
        let revision = view.revision.checked_add(1).ok_or(PendingRoleError::Invalid)?;
        Ok(Decision::event(PendingRoleEvent::Expired(PendingRoleExpired {
            revision,
        })))
    }
}

/// Confirms the durable history already records matching enqueue terms.
pub(crate) fn already_enqueued(
    state: &PendingRoleAggregate,
    request: &PendingRoleRequest,
) -> Result<(), PendingRoleError> {
    match state.view() {
        Some(view) if view.request.same_terms(request) => Ok(()),
        Some(_) => Err(PendingRoleError::Conflict),
        None => Err(PendingRoleError::Unavailable),
    }
}
