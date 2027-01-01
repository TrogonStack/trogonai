use std::time::{Duration, SystemTime};

use trogon_decider_runtime::{Evolve, Terminal as DeciderTerminal, TerminalCheck};

use super::event::{AcceptanceRecorded, Claimed, RelayInvocationEvent, Terminal};
use super::key::{RelayAuditEvent, RelayInvocationKey};
use super::retention::{NONCE_RETENTION_SAFETY_MARGIN, NoncePruneRefusal, NonceRetention};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RelayPhase {
    #[default]
    Missing,
    Claimed,
    Audited,
    SendIntent,
    Completed,
    NotSent,
    OutcomeUnknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelayInvocationTerminalReason {
    Completed,
    NotSent,
    OutcomeUnknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RelayCompletionDetails {
    Completed { result: String, response_bytes: u64 },
    NotSent { reason: String },
    OutcomeUnknown { reason: String },
}

/// Completion evidence from one durable relay journal event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelayCompletion {
    pub event_id: String,
    pub details: RelayCompletionDetails,
    pub provider_status: Option<u16>,
    pub provider_bytes_read: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RelayInvocationState {
    phase: RelayPhase,
    key: Option<RelayInvocationKey>,
    binding_id: Option<String>,
    owner_fence: u64,
    restore_epoch: u64,
    max_acknowledged_expiry: Option<i64>,
    workload: bool,
    acceptance: Option<AcceptanceRecorded>,
    completion: Option<RelayCompletion>,
}

impl RelayInvocationState {
    pub const fn phase(&self) -> RelayPhase {
        self.phase
    }

    pub const fn key(&self) -> Option<&RelayInvocationKey> {
        self.key.as_ref()
    }

    pub fn binding_id(&self) -> Option<&str> {
        self.binding_id.as_deref()
    }

    pub const fn owner_fence(&self) -> u64 {
        self.owner_fence
    }

    pub const fn restore_epoch(&self) -> u64 {
        self.restore_epoch
    }

    pub const fn max_acknowledged_expiry(&self) -> Option<i64> {
        self.max_acknowledged_expiry
    }

    #[must_use]
    pub const fn is_workload(&self) -> bool {
        self.workload
    }

    pub const fn acceptance(&self) -> Option<&AcceptanceRecorded> {
        self.acceptance.as_ref()
    }

    pub fn workload_use(&self) -> Option<&trogonai_connection_audit_proto::audit::v1alpha1::WorkloadUse> {
        self.acceptance.as_ref()?.workload_use.as_ref()
    }

    pub fn acceptance_event_id(&self) -> Option<&str> {
        self.acceptance.as_ref().map(|acceptance| acceptance.event_id.as_str())
    }

    pub const fn completion(&self) -> Option<&RelayCompletion> {
        self.completion.as_ref()
    }

    /// The instant through which the consumed nonce must stay retained.
    pub fn retain_until(&self) -> Option<SystemTime> {
        let expiry = u64::try_from(self.max_acknowledged_expiry?).ok()?;
        SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(expiry))?
            .checked_add(NONCE_RETENTION_SAFETY_MARGIN)
    }

    /// Whether this receipt's consumed nonce may be pruned.
    ///
    /// A non-terminal receipt always has an owner in flight, so it can never
    /// authorize pruning even if the caller's retention view is stale.
    pub fn may_prune_nonce(&self, retention: &NonceRetention, now: SystemTime) -> Result<(), NoncePruneRefusal> {
        if self.completion.is_none() {
            return Err(NoncePruneRefusal::OwnerInFlight);
        }
        retention.may_prune(now)
    }

    fn claimed(claimed: &Claimed) -> Result<Self, RelayEvolveError> {
        Ok(Self {
            phase: RelayPhase::Claimed,
            key: Some(
                RelayInvocationKey::new(
                    claimed.tenant.clone(),
                    claimed.grant_project.clone(),
                    claimed.grant.clone(),
                    claimed.invocation.clone(),
                )
                .map_err(|_| RelayEvolveError::InvalidClaim)?,
            ),
            binding_id: Some(claimed.binding_id.clone()),
            owner_fence: claimed.owner_fence,
            restore_epoch: claimed.restore_epoch,
            max_acknowledged_expiry: claimed.max_acknowledged_expiry,
            workload: claimed.workload,
            acceptance: None,
            completion: None,
        })
    }

    fn require_current_owner(&self, owner_fence: u64, restore_epoch: u64) -> Result<(), RelayEvolveError> {
        if self.restore_epoch != restore_epoch {
            return Err(RelayEvolveError::RestoreEpochMismatch);
        }
        if self.owner_fence != owner_fence {
            return Err(RelayEvolveError::OwnerFenceMismatch);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RelayEvolveError {
    #[error("stored claim is invalid")]
    InvalidClaim,
    #[error("journal has no claim")]
    MissingClaim,
    #[error("journal already has a claim")]
    AlreadyClaimed,
    #[error("event is not valid in the current phase")]
    InvalidTransition,
    #[error("event names a different invocation")]
    ScopeMismatch,
    #[error("event has an unstable audit identity")]
    InvalidEventIdentity,
    #[error("owner fence does not match")]
    OwnerFenceMismatch,
    #[error("restore epoch does not match")]
    RestoreEpochMismatch,
}

impl DeciderTerminal for RelayInvocationState {
    type Reason = RelayInvocationTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        Some(match &state.completion()?.details {
            RelayCompletionDetails::Completed { .. } => RelayInvocationTerminalReason::Completed,
            RelayCompletionDetails::NotSent { .. } => RelayInvocationTerminalReason::NotSent,
            RelayCompletionDetails::OutcomeUnknown { .. } => RelayInvocationTerminalReason::OutcomeUnknown,
        })
    }
}

impl Evolve<RelayInvocationEvent> for RelayInvocationState {
    type Error = RelayEvolveError;

    fn evolve(self, event: &RelayInvocationEvent) -> Result<Self, Self::Error> {
        match event {
            RelayInvocationEvent::Claimed(claimed) => {
                if self.phase != RelayPhase::Missing {
                    return Err(RelayEvolveError::AlreadyClaimed);
                }
                Self::claimed(claimed)
            }
            RelayInvocationEvent::AcceptanceRecorded(acceptance) => {
                if self.phase != RelayPhase::Claimed {
                    return Err(RelayEvolveError::InvalidTransition);
                }
                self.require_current_owner(acceptance.owner_fence, acceptance.restore_epoch)?;
                let key = self.key.as_ref().ok_or(RelayEvolveError::MissingClaim)?;
                if key.invocation() != acceptance.invocation_id
                    || (acceptance.model_use.is_some() && (!self.is_workload() || acceptance.workload_use.is_some()))
                {
                    return Err(RelayEvolveError::ScopeMismatch);
                }
                if acceptance.event_id != key.audit_event_id(RelayAuditEvent::Acceptance) {
                    return Err(RelayEvolveError::InvalidEventIdentity);
                }
                Ok(Self {
                    phase: RelayPhase::Audited,
                    acceptance: Some(acceptance.as_ref().clone()),
                    ..self
                })
            }
            RelayInvocationEvent::SendIntent(intent) => {
                if self.phase != RelayPhase::Audited {
                    return Err(RelayEvolveError::InvalidTransition);
                }
                self.require_current_owner(intent.owner_fence, intent.restore_epoch)?;
                Ok(Self {
                    phase: RelayPhase::SendIntent,
                    ..self
                })
            }
            RelayInvocationEvent::OwnerFenced(fenced) => {
                if !matches!(
                    self.phase,
                    RelayPhase::Claimed | RelayPhase::Audited | RelayPhase::SendIntent
                ) {
                    return Err(RelayEvolveError::InvalidTransition);
                }
                if self.restore_epoch != fenced.restore_epoch {
                    return Err(RelayEvolveError::RestoreEpochMismatch);
                }
                if fenced.owner_fence <= self.owner_fence {
                    return Err(RelayEvolveError::OwnerFenceMismatch);
                }
                Ok(Self {
                    owner_fence: fenced.owner_fence,
                    ..self
                })
            }
            RelayInvocationEvent::Terminal(terminal) => {
                self.require_current_owner(terminal.owner_fence(), terminal.restore_epoch())?;
                let key = self.key.as_ref().ok_or(RelayEvolveError::MissingClaim)?;
                if terminal.event_id() != key.audit_event_id(RelayAuditEvent::Completion) {
                    return Err(RelayEvolveError::InvalidEventIdentity);
                }
                let phase = match (&self.phase, terminal) {
                    (RelayPhase::Claimed | RelayPhase::Audited, Terminal::NotSent { .. }) => RelayPhase::NotSent,
                    (RelayPhase::SendIntent, Terminal::Completed { .. }) => RelayPhase::Completed,
                    (RelayPhase::SendIntent, Terminal::OutcomeUnknown { .. }) => RelayPhase::OutcomeUnknown,
                    _ => return Err(RelayEvolveError::InvalidTransition),
                };
                let (details, provider_status, provider_bytes_read) = match terminal {
                    Terminal::Completed {
                        result,
                        response_bytes,
                        provider_status,
                        provider_bytes_read,
                        ..
                    } => (
                        RelayCompletionDetails::Completed {
                            result: result.clone(),
                            response_bytes: *response_bytes,
                        },
                        *provider_status,
                        *provider_bytes_read,
                    ),
                    Terminal::NotSent { reason, .. } => {
                        (RelayCompletionDetails::NotSent { reason: reason.clone() }, None, None)
                    }
                    Terminal::OutcomeUnknown { reason, .. } => (
                        RelayCompletionDetails::OutcomeUnknown { reason: reason.clone() },
                        None,
                        None,
                    ),
                };
                Ok(Self {
                    phase,
                    completion: Some(RelayCompletion {
                        event_id: terminal.event_id().to_owned(),
                        details,
                        provider_status,
                        provider_bytes_read,
                    }),
                    ..self
                })
            }
        }
    }
}
