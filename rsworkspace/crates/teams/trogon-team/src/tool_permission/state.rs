use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogon_decider::Evolve;

use super::{
    PersonId, ToolPermissionDecision, ToolPermissionError, ToolPermissionEvent, ToolPermissionScope,
    ToolPermissionStreamId, UnixMillis,
    domain::validate_lifetime,
    events::{ToolPermissionConsumed, ToolPermissionDecided, ToolPermissionRequested, ToolPermissionWithdrawn},
};

/// Durable snapshot of one tool-permission stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ToolPermissionSnapshot {
    pub scope: Option<ToolPermissionScope>,
    pub revision: Option<u64>,
    pub phase: ToolPermissionPhase,
}

/// Lifecycle phase after replaying the ordered history.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ToolPermissionPhase {
    #[default]
    Missing,
    Pending {
        requested_at: UnixMillis,
        expires_at: UnixMillis,
    },
    Approved {
        person_id: PersonId,
        decided_at: UnixMillis,
        requested_at: UnixMillis,
        expires_at: UnixMillis,
    },
    Denied {
        person_id: PersonId,
        decided_at: UnixMillis,
        requested_at: UnixMillis,
        expires_at: UnixMillis,
    },
    Withdrawn {
        withdrawn_at: UnixMillis,
        requested_at: UnixMillis,
        expires_at: UnixMillis,
    },
    Consumed {
        person_id: PersonId,
        decided_at: UnixMillis,
        consumed_at: UnixMillis,
        requested_at: UnixMillis,
        expires_at: UnixMillis,
    },
}

/// Derived status for reads. Time expiry is never stored; Pending or Approved at
/// or after the exclusive `expires_at` surfaces as [`ToolPermissionStatus::Expired`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPermissionStatus {
    Missing,
    Pending,
    Approved,
    Denied,
    Expired,
    Withdrawn,
    Consumed,
}

/// Replay of a single tool-permission request history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolPermissionState(ToolPermissionSnapshot);

impl ToolPermissionState {
    pub fn snapshot(&self) -> &ToolPermissionSnapshot {
        &self.0
    }

    pub fn phase(&self) -> &ToolPermissionPhase {
        &self.0.phase
    }

    pub fn revision(&self) -> Option<u64> {
        self.0.revision
    }

    /// Derives the user-facing status from durable history and the host clock.
    pub fn status_at(&self, now: UnixMillis) -> ToolPermissionStatus {
        match &self.0.phase {
            ToolPermissionPhase::Missing => ToolPermissionStatus::Missing,
            ToolPermissionPhase::Pending { expires_at, .. } => {
                if *expires_at <= now {
                    ToolPermissionStatus::Expired
                } else {
                    ToolPermissionStatus::Pending
                }
            }
            ToolPermissionPhase::Approved { expires_at, .. } => {
                if *expires_at <= now {
                    ToolPermissionStatus::Expired
                } else {
                    ToolPermissionStatus::Approved
                }
            }
            ToolPermissionPhase::Denied { .. } => ToolPermissionStatus::Denied,
            ToolPermissionPhase::Withdrawn { .. } => ToolPermissionStatus::Withdrawn,
            ToolPermissionPhase::Consumed { .. } => ToolPermissionStatus::Consumed,
        }
    }

    pub fn replay(
        stream: &ToolPermissionStreamId,
        events: &[ToolPermissionEvent],
    ) -> Result<Self, ToolPermissionError> {
        let state = events.iter().try_fold(Self::default(), Self::evolve)?;
        if !events.is_empty() && state.0.scope.as_ref() != Some(stream.scope()) {
            return Err(ToolPermissionError::WrongStream);
        }
        Ok(state)
    }

    pub(super) fn require_scope(&self, scope: &ToolPermissionScope) -> Result<(), ToolPermissionError> {
        match &self.0.scope {
            Some(current) if current == scope => Ok(()),
            Some(_) => Err(ToolPermissionError::WrongStream),
            None => Err(ToolPermissionError::MissingPermission),
        }
    }

    fn require_next(&self, scope: &ToolPermissionScope, revision: u64) -> Result<(), ToolPermissionError> {
        self.require_scope(scope)?;
        let current = self.0.revision.ok_or(ToolPermissionError::InvalidSnapshot)?;
        let next = current.checked_add(1).ok_or(ToolPermissionError::InvalidRevision)?;
        if revision > super::TOOL_PERMISSION_HISTORY_LIMIT.get() {
            return Err(ToolPermissionError::HistoryLimit);
        }
        if revision != next {
            return Err(ToolPermissionError::InvalidRevision);
        }
        Ok(())
    }

    pub(super) fn next_revision(
        &self,
        stream: &ToolPermissionStreamId,
        expected: NonZeroU64,
    ) -> Result<u64, ToolPermissionError> {
        self.require_scope(stream.scope())?;
        let current = self.0.revision.ok_or(ToolPermissionError::InvalidSnapshot)?;
        if current != expected.get() {
            return Err(ToolPermissionError::StaleRevision);
        }
        if expected >= super::TOOL_PERMISSION_HISTORY_LIMIT {
            return Err(ToolPermissionError::HistoryLimit);
        }
        current.checked_add(1).ok_or(ToolPermissionError::InvalidRevision)
    }

    /// Pending requests at or after exclusive expiry reject further decisions.
    pub(super) fn require_live_pending(&self, now: UnixMillis) -> Result<(), ToolPermissionError> {
        match &self.0.phase {
            ToolPermissionPhase::Pending { expires_at, .. } => {
                if *expires_at <= now {
                    return Err(ToolPermissionError::Expired);
                }
                Ok(())
            }
            ToolPermissionPhase::Missing => Err(ToolPermissionError::MissingPermission),
            ToolPermissionPhase::Approved { .. }
            | ToolPermissionPhase::Denied { .. }
            | ToolPermissionPhase::Withdrawn { .. }
            | ToolPermissionPhase::Consumed { .. } => Err(ToolPermissionError::AlreadyTerminal),
        }
    }

    /// Unused approvals at or after exclusive expiry reject consume.
    pub(super) fn require_live_approved(&self, now: UnixMillis) -> Result<(), ToolPermissionError> {
        match &self.0.phase {
            ToolPermissionPhase::Approved { expires_at, .. } => {
                if *expires_at <= now {
                    return Err(ToolPermissionError::Expired);
                }
                Ok(())
            }
            ToolPermissionPhase::Missing | ToolPermissionPhase::Pending { .. } => Err(ToolPermissionError::NotApproved),
            ToolPermissionPhase::Denied { .. }
            | ToolPermissionPhase::Withdrawn { .. }
            | ToolPermissionPhase::Consumed { .. } => Err(ToolPermissionError::AlreadyTerminal),
        }
    }

    /// Expected revision observed when the terminal decision was first taken.
    pub(super) fn require_original_expected(&self, expected: NonZeroU64) -> Result<(), ToolPermissionError> {
        let current = self.0.revision.ok_or(ToolPermissionError::InvalidSnapshot)?;
        let original = current.checked_sub(1).ok_or(ToolPermissionError::InvalidRevision)?;
        if expected.get() != original {
            return Err(ToolPermissionError::StaleRevision);
        }
        Ok(())
    }

    pub(super) fn matching_request(&self, requested_at: UnixMillis, expires_at: UnixMillis) -> ToolPermissionError {
        match &self.0.phase {
            ToolPermissionPhase::Pending {
                requested_at: current_requested,
                expires_at: current_expires,
            } => {
                if *current_requested == requested_at && *current_expires == expires_at {
                    ToolPermissionError::Idempotent
                } else {
                    ToolPermissionError::Conflict
                }
            }
            ToolPermissionPhase::Approved {
                requested_at: current_requested,
                expires_at: current_expires,
                ..
            }
            | ToolPermissionPhase::Denied {
                requested_at: current_requested,
                expires_at: current_expires,
                ..
            }
            | ToolPermissionPhase::Withdrawn {
                requested_at: current_requested,
                expires_at: current_expires,
                ..
            }
            | ToolPermissionPhase::Consumed {
                requested_at: current_requested,
                expires_at: current_expires,
                ..
            } => {
                if *current_requested == requested_at && *current_expires == expires_at {
                    ToolPermissionError::AlreadyTerminal
                } else {
                    ToolPermissionError::Conflict
                }
            }
            ToolPermissionPhase::Missing => ToolPermissionError::MissingPermission,
        }
    }

    pub(super) fn matching_decision(
        &self,
        person_id: &PersonId,
        decision: ToolPermissionDecision,
    ) -> ToolPermissionError {
        match (&self.0.phase, decision) {
            (
                ToolPermissionPhase::Approved {
                    person_id: current_person,
                    ..
                },
                ToolPermissionDecision::ApproveOnce,
            )
            | (
                ToolPermissionPhase::Denied {
                    person_id: current_person,
                    ..
                },
                ToolPermissionDecision::Deny,
            ) if current_person == person_id => ToolPermissionError::Idempotent,
            (ToolPermissionPhase::Approved { .. } | ToolPermissionPhase::Denied { .. }, _) => {
                ToolPermissionError::Conflict
            }
            (ToolPermissionPhase::Pending { .. } | ToolPermissionPhase::Missing, _) => {
                ToolPermissionError::MissingPermission
            }
            (ToolPermissionPhase::Withdrawn { .. } | ToolPermissionPhase::Consumed { .. }, _) => {
                ToolPermissionError::AlreadyTerminal
            }
        }
    }

    pub(super) fn matching_withdrawal(&self) -> ToolPermissionError {
        match &self.0.phase {
            ToolPermissionPhase::Withdrawn { .. } => ToolPermissionError::Idempotent,
            ToolPermissionPhase::Pending { .. }
            | ToolPermissionPhase::Approved { .. }
            | ToolPermissionPhase::Missing => ToolPermissionError::MissingPermission,
            ToolPermissionPhase::Denied { .. } | ToolPermissionPhase::Consumed { .. } => {
                ToolPermissionError::AlreadyTerminal
            }
        }
    }

    pub(super) fn matching_consume(&self) -> ToolPermissionError {
        match &self.0.phase {
            ToolPermissionPhase::Consumed { .. } => ToolPermissionError::Idempotent,
            ToolPermissionPhase::Approved { .. }
            | ToolPermissionPhase::Pending { .. }
            | ToolPermissionPhase::Missing => ToolPermissionError::MissingPermission,
            ToolPermissionPhase::Denied { .. } | ToolPermissionPhase::Withdrawn { .. } => {
                ToolPermissionError::AlreadyTerminal
            }
        }
    }
}

impl Evolve<ToolPermissionEvent> for ToolPermissionState {
    type Error = ToolPermissionError;

    fn evolve(mut self, event: &ToolPermissionEvent) -> Result<Self, ToolPermissionError> {
        match event {
            ToolPermissionEvent::Requested(ToolPermissionRequested {
                scope,
                revision,
                requested_at,
                expires_at,
            }) => {
                if !matches!(self.0.phase, ToolPermissionPhase::Missing) {
                    return Err(ToolPermissionError::AlreadyRequested);
                }
                if *revision != 1 {
                    return Err(ToolPermissionError::InvalidRevision);
                }
                scope.validate()?;
                validate_lifetime(*requested_at, *expires_at)?;
                self.0.scope = Some(scope.clone());
                self.0.revision = Some(*revision);
                self.0.phase = ToolPermissionPhase::Pending {
                    requested_at: *requested_at,
                    expires_at: *expires_at,
                };
            }
            ToolPermissionEvent::Decided(ToolPermissionDecided {
                scope,
                revision,
                person_id,
                decision,
                decided_at,
            }) => {
                self.require_next(scope, *revision)?;
                let (requested_at, expires_at) = match self.0.phase {
                    ToolPermissionPhase::Pending {
                        requested_at,
                        expires_at,
                    } => (requested_at, expires_at),
                    ToolPermissionPhase::Missing => return Err(ToolPermissionError::MissingPermission),
                    ToolPermissionPhase::Approved { .. }
                    | ToolPermissionPhase::Denied { .. }
                    | ToolPermissionPhase::Withdrawn { .. }
                    | ToolPermissionPhase::Consumed { .. } => {
                        return Err(ToolPermissionError::AlreadyTerminal);
                    }
                };
                // Exclusive expiry: decisions at expires_at are already late.
                if *decided_at >= expires_at {
                    return Err(ToolPermissionError::Expired);
                }
                if *decided_at < requested_at {
                    return Err(ToolPermissionError::InvalidExpiry);
                }
                self.0.revision = Some(*revision);
                self.0.phase = match decision {
                    ToolPermissionDecision::ApproveOnce => ToolPermissionPhase::Approved {
                        person_id: person_id.clone(),
                        decided_at: *decided_at,
                        requested_at,
                        expires_at,
                    },
                    ToolPermissionDecision::Deny => ToolPermissionPhase::Denied {
                        person_id: person_id.clone(),
                        decided_at: *decided_at,
                        requested_at,
                        expires_at,
                    },
                };
            }
            ToolPermissionEvent::Withdrawn(ToolPermissionWithdrawn {
                scope,
                revision,
                withdrawn_at,
            }) => {
                self.require_next(scope, *revision)?;
                let (requested_at, expires_at, decided_at) = match self.0.phase {
                    ToolPermissionPhase::Pending {
                        requested_at,
                        expires_at,
                    } => (requested_at, expires_at, None),
                    ToolPermissionPhase::Approved {
                        decided_at,
                        requested_at,
                        expires_at,
                        ..
                    } => (requested_at, expires_at, Some(decided_at)),
                    ToolPermissionPhase::Missing => return Err(ToolPermissionError::MissingPermission),
                    ToolPermissionPhase::Denied { .. }
                    | ToolPermissionPhase::Withdrawn { .. }
                    | ToolPermissionPhase::Consumed { .. } => {
                        return Err(ToolPermissionError::AlreadyTerminal);
                    }
                };
                if *withdrawn_at < requested_at {
                    return Err(ToolPermissionError::InvalidExpiry);
                }
                if decided_at.is_some_and(|decided_at| *withdrawn_at < decided_at) {
                    return Err(ToolPermissionError::InvalidExpiry);
                }
                self.0.revision = Some(*revision);
                self.0.phase = ToolPermissionPhase::Withdrawn {
                    withdrawn_at: *withdrawn_at,
                    requested_at,
                    expires_at,
                };
            }
            ToolPermissionEvent::Consumed(ToolPermissionConsumed {
                scope,
                revision,
                consumed_at,
            }) => {
                self.require_next(scope, *revision)?;
                let (person_id, decided_at, requested_at, expires_at) = match self.0.phase {
                    ToolPermissionPhase::Approved {
                        person_id,
                        decided_at,
                        requested_at,
                        expires_at,
                    } => (person_id, decided_at, requested_at, expires_at),
                    ToolPermissionPhase::Missing | ToolPermissionPhase::Pending { .. } => {
                        return Err(ToolPermissionError::NotApproved);
                    }
                    ToolPermissionPhase::Denied { .. }
                    | ToolPermissionPhase::Withdrawn { .. }
                    | ToolPermissionPhase::Consumed { .. } => {
                        return Err(ToolPermissionError::AlreadyTerminal);
                    }
                };
                if *consumed_at >= expires_at {
                    return Err(ToolPermissionError::Expired);
                }
                if *consumed_at < decided_at {
                    return Err(ToolPermissionError::InvalidExpiry);
                }
                self.0.revision = Some(*revision);
                self.0.phase = ToolPermissionPhase::Consumed {
                    person_id,
                    decided_at,
                    consumed_at: *consumed_at,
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
