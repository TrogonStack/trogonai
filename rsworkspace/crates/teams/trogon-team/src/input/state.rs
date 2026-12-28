use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogon_decider::Evolve;

use super::{
    InputError, InputEvent, InputScope, InputStreamId, PersonId, SessionInputDecision, UnixMillis,
    domain::validate_lifetime,
    events::{InputAnswered, InputRequested, InputWithdrawn},
};

/// Durable snapshot of one input stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InputSnapshot {
    pub scope: Option<InputScope>,
    pub revision: Option<u64>,
    pub phase: InputPhase,
}

/// Lifecycle phase after replaying the ordered history.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum InputPhase {
    #[default]
    Missing,
    Pending {
        requested_at: UnixMillis,
        expires_at: UnixMillis,
    },
    Answered {
        person_id: PersonId,
        decision: SessionInputDecision,
        decided_at: UnixMillis,
        requested_at: UnixMillis,
        expires_at: UnixMillis,
    },
    Withdrawn {
        withdrawn_at: UnixMillis,
        requested_at: UnixMillis,
        expires_at: UnixMillis,
    },
}

/// Derived status for reads. Time expiry is never stored; Pending at or after
/// the exclusive `expires_at` surfaces as [`InputStatus::Expired`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputStatus {
    Missing,
    Pending,
    Answered,
    Declined,
    Expired,
    Withdrawn,
}

/// Replay of a single Session input request history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputState(InputSnapshot);

impl InputState {
    pub fn snapshot(&self) -> &InputSnapshot {
        &self.0
    }

    pub fn phase(&self) -> &InputPhase {
        &self.0.phase
    }

    pub fn revision(&self) -> Option<u64> {
        self.0.revision
    }

    /// Derives the user-facing status from durable history and the host clock.
    pub fn status_at(&self, now: UnixMillis) -> InputStatus {
        match &self.0.phase {
            InputPhase::Missing => InputStatus::Missing,
            InputPhase::Pending { expires_at, .. } => {
                if *expires_at <= now {
                    InputStatus::Expired
                } else {
                    InputStatus::Pending
                }
            }
            InputPhase::Answered { decision, .. } => match decision {
                SessionInputDecision::Decline => InputStatus::Declined,
                SessionInputDecision::Correctness
                | SessionInputDecision::Security
                | SessionInputDecision::Performance => InputStatus::Answered,
            },
            InputPhase::Withdrawn { .. } => InputStatus::Withdrawn,
        }
    }

    pub fn replay(stream: &InputStreamId, events: &[InputEvent]) -> Result<Self, InputError> {
        let state = events.iter().try_fold(Self::default(), Self::evolve)?;
        if !events.is_empty() && state.0.scope.as_ref() != Some(stream.scope()) {
            return Err(InputError::WrongStream);
        }
        Ok(state)
    }

    pub(super) fn require_scope(&self, scope: &InputScope) -> Result<(), InputError> {
        match &self.0.scope {
            Some(current) if current == scope => Ok(()),
            Some(_) => Err(InputError::WrongStream),
            None => Err(InputError::MissingInput),
        }
    }

    fn require_next(&self, scope: &InputScope, revision: u64) -> Result<(), InputError> {
        self.require_scope(scope)?;
        let current = self.0.revision.ok_or(InputError::InvalidSnapshot)?;
        let next = current.checked_add(1).ok_or(InputError::InvalidRevision)?;
        if revision > super::INPUT_HISTORY_LIMIT.get() {
            return Err(InputError::HistoryLimit);
        }
        if revision != next {
            return Err(InputError::InvalidRevision);
        }
        Ok(())
    }

    pub(super) fn next_revision(&self, stream: &InputStreamId, expected: NonZeroU64) -> Result<u64, InputError> {
        self.require_scope(stream.scope())?;
        let current = self.0.revision.ok_or(InputError::InvalidSnapshot)?;
        if current != expected.get() {
            return Err(InputError::StaleRevision);
        }
        if expected >= super::INPUT_HISTORY_LIMIT {
            return Err(InputError::HistoryLimit);
        }
        current.checked_add(1).ok_or(InputError::InvalidRevision)
    }

    /// Pending requests at or after exclusive expiry reject further answers.
    pub(super) fn require_live_pending(&self, now: UnixMillis) -> Result<(), InputError> {
        match &self.0.phase {
            InputPhase::Pending { expires_at, .. } => {
                if *expires_at <= now {
                    return Err(InputError::Expired);
                }
                Ok(())
            }
            InputPhase::Missing => Err(InputError::MissingInput),
            InputPhase::Answered { .. } | InputPhase::Withdrawn { .. } => Err(InputError::AlreadyTerminal),
        }
    }

    /// Expected revision observed when the terminal decision was first taken.
    pub(super) fn require_original_expected(&self, expected: NonZeroU64) -> Result<(), InputError> {
        let current = self.0.revision.ok_or(InputError::InvalidSnapshot)?;
        let original = current.checked_sub(1).ok_or(InputError::InvalidRevision)?;
        if expected.get() != original {
            return Err(InputError::StaleRevision);
        }
        Ok(())
    }

    pub(super) fn matching_request(&self, requested_at: UnixMillis, expires_at: UnixMillis) -> InputError {
        match &self.0.phase {
            InputPhase::Pending {
                requested_at: current_requested,
                expires_at: current_expires,
            } => {
                if *current_requested == requested_at && *current_expires == expires_at {
                    InputError::Idempotent
                } else {
                    InputError::Conflict
                }
            }
            InputPhase::Answered {
                requested_at: current_requested,
                expires_at: current_expires,
                ..
            }
            | InputPhase::Withdrawn {
                requested_at: current_requested,
                expires_at: current_expires,
                ..
            } => {
                if *current_requested == requested_at && *current_expires == expires_at {
                    InputError::AlreadyTerminal
                } else {
                    InputError::Conflict
                }
            }
            InputPhase::Missing => InputError::MissingInput,
        }
    }

    pub(super) fn matching_answer(&self, person_id: &PersonId, decision: SessionInputDecision) -> InputError {
        match &self.0.phase {
            InputPhase::Answered {
                person_id: current_person,
                decision: current_decision,
                ..
            } => {
                if current_person == person_id && *current_decision == decision {
                    InputError::Idempotent
                } else {
                    InputError::Conflict
                }
            }
            InputPhase::Pending { .. } | InputPhase::Missing => InputError::MissingInput,
            InputPhase::Withdrawn { .. } => InputError::AlreadyTerminal,
        }
    }

    pub(super) fn matching_withdrawal(&self) -> InputError {
        match &self.0.phase {
            InputPhase::Withdrawn { .. } => InputError::Idempotent,
            InputPhase::Pending { .. } | InputPhase::Missing => InputError::MissingInput,
            InputPhase::Answered { .. } => InputError::AlreadyTerminal,
        }
    }
}

impl Evolve<InputEvent> for InputState {
    type Error = InputError;

    fn evolve(mut self, event: &InputEvent) -> Result<Self, InputError> {
        match event {
            InputEvent::Requested(InputRequested {
                scope,
                revision,
                requested_at,
                expires_at,
            }) => {
                if !matches!(self.0.phase, InputPhase::Missing) {
                    return Err(InputError::AlreadyRequested);
                }
                if *revision != 1 {
                    return Err(InputError::InvalidRevision);
                }
                scope.validate()?;
                validate_lifetime(*requested_at, *expires_at)?;
                self.0.scope = Some(scope.clone());
                self.0.revision = Some(*revision);
                self.0.phase = InputPhase::Pending {
                    requested_at: *requested_at,
                    expires_at: *expires_at,
                };
            }
            InputEvent::Answered(InputAnswered {
                scope,
                revision,
                person_id,
                decision,
                decided_at,
            }) => {
                self.require_next(scope, *revision)?;
                let (requested_at, expires_at) = match self.0.phase {
                    InputPhase::Pending {
                        requested_at,
                        expires_at,
                    } => (requested_at, expires_at),
                    InputPhase::Missing => return Err(InputError::MissingInput),
                    InputPhase::Answered { .. } | InputPhase::Withdrawn { .. } => {
                        return Err(InputError::AlreadyTerminal);
                    }
                };
                if person_id.as_str().is_empty() {
                    return Err(InputError::InvalidId);
                }
                // Exclusive expiry: decisions at expires_at are already late.
                if *decided_at >= expires_at {
                    return Err(InputError::Expired);
                }
                if *decided_at < requested_at {
                    return Err(InputError::InvalidExpiry);
                }
                self.0.revision = Some(*revision);
                self.0.phase = InputPhase::Answered {
                    person_id: person_id.clone(),
                    decision: *decision,
                    decided_at: *decided_at,
                    requested_at,
                    expires_at,
                };
            }
            InputEvent::Withdrawn(InputWithdrawn {
                scope,
                revision,
                withdrawn_at,
            }) => {
                self.require_next(scope, *revision)?;
                let (requested_at, expires_at) = match self.0.phase {
                    InputPhase::Pending {
                        requested_at,
                        expires_at,
                    } => (requested_at, expires_at),
                    InputPhase::Missing => return Err(InputError::MissingInput),
                    InputPhase::Answered { .. } | InputPhase::Withdrawn { .. } => {
                        return Err(InputError::AlreadyTerminal);
                    }
                };
                if *withdrawn_at < requested_at {
                    return Err(InputError::InvalidExpiry);
                }
                self.0.revision = Some(*revision);
                self.0.phase = InputPhase::Withdrawn {
                    withdrawn_at: *withdrawn_at,
                    requested_at,
                    expires_at,
                };
            }
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests;
