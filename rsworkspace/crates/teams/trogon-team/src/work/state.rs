use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogon_decider::Evolve;

use super::{
    Budget, CallerId, CapabilityId, CorrelationId, EvidenceRef, FencingToken, OfferId, PRIVATE_WORK_ATTEMPT_LIMIT,
    PrivateRecipient, ResultId, RoleId, UnixMillis, WorkError, WorkEvent, WorkScope, WorkStreamId,
    events::{
        PrivateWorkFailure, WorkCancelled, WorkClaimed, WorkCompleted, WorkOffered, WorkPrivateOffered, WorkRenewed,
    },
};

/// Durable snapshot of one work stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkSnapshot {
    pub scope: Option<WorkScope>,
    pub revision: Option<u64>,
    pub phase: WorkPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_recipient: Option<PrivateRecipient>,
}

/// Lifecycle phase after replaying the ordered history.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum WorkPhase {
    #[default]
    Missing,
    Offered {
        offer_id: OfferId,
        role: RoleId,
        correlation: CorrelationId,
        evidence: EvidenceRef,
        required_capabilities: Vec<CapabilityId>,
        budget: Budget,
    },
    Claimed {
        offer_id: OfferId,
        role: RoleId,
        correlation: CorrelationId,
        evidence: EvidenceRef,
        required_capabilities: Vec<CapabilityId>,
        offer_budget: Budget,
        fencing_token: FencingToken,
        caller: CallerId,
        capabilities: Vec<CapabilityId>,
        budget: Budget,
        expires_at: UnixMillis,
    },
    Completed {
        offer_id: OfferId,
        role: RoleId,
        offer_correlation: CorrelationId,
        offer_evidence: EvidenceRef,
        required_capabilities: Vec<CapabilityId>,
        offer_budget: Budget,
        /// Older snapshots lack this value. Full event replay always supplies it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claim_budget: Option<Budget>,
        fencing_token: FencingToken,
        caller: CallerId,
        result_id: ResultId,
        correlation: CorrelationId,
        evidence: EvidenceRef,
    },
    Cancelled {
        offer_id: OfferId,
        role: RoleId,
        fencing_token: Option<FencingToken>,
        caller: Option<CallerId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<PrivateWorkFailure>,
    },
}

/// Replay of a single task's offer and claim history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkState(WorkSnapshot);

impl WorkState {
    pub fn snapshot(&self) -> &WorkSnapshot {
        &self.0
    }

    /// Rebuilds state from a previously observed snapshot for host retries.
    pub fn from_snapshot(snapshot: WorkSnapshot) -> Self {
        Self(snapshot)
    }

    pub fn phase(&self) -> &WorkPhase {
        &self.0.phase
    }

    pub fn revision(&self) -> Option<u64> {
        self.0.revision
    }

    pub fn private_recipient(&self) -> Option<&PrivateRecipient> {
        self.0.private_recipient.as_ref()
    }

    pub fn replay(stream: &WorkStreamId, events: &[WorkEvent]) -> Result<Self, WorkError> {
        let state = events.iter().try_fold(Self::default(), Self::evolve)?;
        if !events.is_empty() && state.0.scope.as_ref() != Some(stream.scope()) {
            return Err(WorkError::WrongStream);
        }
        Ok(state)
    }

    pub(super) fn require_missing(&self) -> Result<(), WorkError> {
        match self.0.phase {
            WorkPhase::Missing => Ok(()),
            _ => Err(WorkError::AlreadyOffered),
        }
    }

    fn require_scope(&self, scope: &WorkScope) -> Result<(), WorkError> {
        match &self.0.scope {
            Some(current) if current == scope => Ok(()),
            Some(_) => Err(WorkError::WrongStream),
            None => Err(WorkError::MissingWork),
        }
    }

    fn require_next(&self, scope: &WorkScope, revision: u64) -> Result<(), WorkError> {
        self.require_scope(scope)?;
        let current = self.0.revision.ok_or(WorkError::InvalidSnapshot)?;
        let next = current.checked_add(1).ok_or(WorkError::InvalidRevision)?;
        if revision > super::WORK_HISTORY_LIMIT.get() {
            return Err(WorkError::HistoryLimit);
        }
        if revision != next {
            return Err(WorkError::InvalidRevision);
        }
        Ok(())
    }

    pub(super) fn next_revision(&self, stream: &WorkStreamId, expected: NonZeroU64) -> Result<u64, WorkError> {
        self.require_scope(stream.scope())?;
        let current = self.0.revision.ok_or(WorkError::InvalidSnapshot)?;
        if current != expected.get() {
            return Err(WorkError::StaleRevision);
        }
        if expected >= super::WORK_HISTORY_LIMIT {
            return Err(WorkError::HistoryLimit);
        }
        current.checked_add(1).ok_or(WorkError::InvalidRevision)
    }

    pub(super) fn matching_offer(
        &self,
        offer_id: &OfferId,
        role: &RoleId,
        correlation: &CorrelationId,
        evidence: &EvidenceRef,
        required_capabilities: &[CapabilityId],
        budget: Budget,
    ) -> WorkError {
        let (current_offer, current_role, current_correlation, current_evidence, caps, limit) = match &self.0.phase {
            WorkPhase::Offered {
                offer_id,
                role,
                correlation,
                evidence,
                required_capabilities,
                budget,
            }
            | WorkPhase::Claimed {
                offer_id,
                role,
                correlation,
                evidence,
                required_capabilities,
                offer_budget: budget,
                ..
            }
            | WorkPhase::Completed {
                offer_id,
                role,
                offer_correlation: correlation,
                offer_evidence: evidence,
                required_capabilities,
                offer_budget: budget,
                ..
            } => (offer_id, role, correlation, evidence, required_capabilities, budget),
            WorkPhase::Cancelled { offer_id: current, .. } if current == offer_id => return WorkError::AlreadyTerminal,
            WorkPhase::Cancelled { .. } => return WorkError::AlreadyOffered,
            WorkPhase::Missing => return WorkError::MissingWork,
        };
        if current_offer != offer_id {
            return WorkError::AlreadyOffered;
        }
        if caps != required_capabilities || *limit != budget {
            return WorkError::Conflict;
        }
        if current_role != role || current_correlation != correlation || current_evidence != evidence {
            return WorkError::Conflict;
        }
        WorkError::Idempotent
    }

    pub(super) fn matching_completion(
        &self,
        fencing_token: FencingToken,
        caller: &CallerId,
        result_id: &ResultId,
        correlation: &CorrelationId,
        evidence: &EvidenceRef,
    ) -> WorkError {
        match &self.0.phase {
            WorkPhase::Completed {
                fencing_token: current_fence,
                caller: current_caller,
                result_id: current_result,
                correlation: current_correlation,
                evidence: current_evidence,
                ..
            } => {
                if *current_fence != fencing_token {
                    return WorkError::StaleFence;
                }
                if current_caller != caller {
                    return WorkError::WrongCaller;
                }
                if current_result == result_id && current_correlation == correlation && current_evidence == evidence {
                    WorkError::Idempotent
                } else {
                    WorkError::Conflict
                }
            }
            WorkPhase::Claimed { .. } => WorkError::MissingWork,
            WorkPhase::Offered { .. } | WorkPhase::Missing => WorkError::NotClaimed,
            WorkPhase::Cancelled { .. } => WorkError::AlreadyTerminal,
        }
    }

    fn apply_offered(&mut self, offered: &WorkOffered, recipient: Option<PrivateRecipient>) -> Result<(), WorkError> {
        self.require_missing()?;
        if offered.revision != 1 {
            return Err(WorkError::InvalidRevision);
        }
        self.0.scope = Some(offered.scope.clone());
        self.0.revision = Some(offered.revision);
        self.0.private_recipient = recipient;
        self.0.phase = WorkPhase::Offered {
            offer_id: offered.offer_id.clone(),
            role: offered.role.clone(),
            correlation: offered.correlation.clone(),
            evidence: offered.evidence.clone(),
            required_capabilities: offered.required_capabilities.clone(),
            budget: offered.budget,
        };
        Ok(())
    }

    fn require_claim_caller(&self, caller: &CallerId) -> Result<(), WorkError> {
        if let Some(recipient) = &self.0.private_recipient
            && caller != recipient.caller()
        {
            return Err(WorkError::WrongCaller);
        }
        Ok(())
    }

    /// Rejects failure closures that cannot follow the durable history.
    ///
    /// Pass `now` when deciding from a trusted host clock. Replay omits it and
    /// only checks structural constraints such as private binding and fence.
    pub(super) fn require_private_failure(
        &self,
        failure: PrivateWorkFailure,
        now: Option<UnixMillis>,
    ) -> Result<(), WorkError> {
        if self.0.private_recipient.is_none() {
            return Err(WorkError::Conflict);
        }
        match failure {
            PrivateWorkFailure::DeliveryFailed => match self.0.phase {
                WorkPhase::Offered { .. } | WorkPhase::Claimed { .. } => Ok(()),
                WorkPhase::Missing | WorkPhase::Completed { .. } | WorkPhase::Cancelled { .. } => {
                    Err(WorkError::Conflict)
                }
            },
            PrivateWorkFailure::RetriesExhausted => match &self.0.phase {
                WorkPhase::Claimed {
                    fencing_token,
                    expires_at,
                    ..
                } => {
                    if fencing_token.get() < PRIVATE_WORK_ATTEMPT_LIMIT {
                        return Err(WorkError::Conflict);
                    }
                    if let Some(now) = now
                        && *expires_at > now
                    {
                        return Err(WorkError::ClaimHeld);
                    }
                    Ok(())
                }
                WorkPhase::Missing
                | WorkPhase::Offered { .. }
                | WorkPhase::Completed { .. }
                | WorkPhase::Cancelled { .. } => Err(WorkError::Conflict),
            },
        }
    }
}

impl Evolve<WorkEvent> for WorkState {
    type Error = WorkError;

    fn evolve(mut self, event: &WorkEvent) -> Result<Self, WorkError> {
        match event {
            WorkEvent::Offered(offered) => {
                self.apply_offered(offered, None)?;
            }
            WorkEvent::PrivateOffered(WorkPrivateOffered { offered, recipient }) => {
                self.apply_offered(offered, Some(recipient.clone()))?;
            }
            WorkEvent::Claimed(WorkClaimed {
                scope,
                revision,
                fencing_token,
                caller,
                role,
                capabilities,
                budget,
                expires_at,
            }) => {
                self.require_next(scope, *revision)?;
                self.require_claim_caller(caller)?;
                let (offer_id, offer_role, correlation, evidence, required_capabilities, offer_budget, expected_fence) =
                    match &self.0.phase {
                        WorkPhase::Offered {
                            offer_id,
                            role: offer_role,
                            correlation,
                            evidence,
                            required_capabilities,
                            budget: offer_budget,
                        } => (
                            offer_id.clone(),
                            offer_role.clone(),
                            correlation.clone(),
                            evidence.clone(),
                            required_capabilities.clone(),
                            *offer_budget,
                            FencingToken::INITIAL,
                        ),
                        WorkPhase::Claimed {
                            offer_id,
                            role: offer_role,
                            correlation,
                            evidence,
                            required_capabilities,
                            offer_budget,
                            fencing_token: previous,
                            ..
                        } => (
                            offer_id.clone(),
                            offer_role.clone(),
                            correlation.clone(),
                            evidence.clone(),
                            required_capabilities.clone(),
                            *offer_budget,
                            previous.next()?,
                        ),
                        WorkPhase::Missing => return Err(WorkError::MissingWork),
                        WorkPhase::Completed { .. } | WorkPhase::Cancelled { .. } => {
                            return Err(WorkError::AlreadyTerminal);
                        }
                    };
                if offer_role != *role {
                    return Err(WorkError::WrongRole);
                }
                if *fencing_token != expected_fence {
                    return Err(WorkError::InvalidFence);
                }
                self.0.revision = Some(*revision);
                self.0.phase = WorkPhase::Claimed {
                    offer_id,
                    role: role.clone(),
                    correlation,
                    evidence,
                    required_capabilities,
                    offer_budget,
                    fencing_token: *fencing_token,
                    caller: caller.clone(),
                    capabilities: capabilities.clone(),
                    budget: *budget,
                    expires_at: *expires_at,
                };
            }
            WorkEvent::Renewed(WorkRenewed {
                scope,
                revision,
                fencing_token,
                caller,
                expires_at,
            }) => {
                self.require_next(scope, *revision)?;
                let WorkPhase::Claimed {
                    fencing_token: current_fence,
                    caller: current_caller,
                    expires_at: current_expiry,
                    ..
                } = &mut self.0.phase
                else {
                    return Err(WorkError::NotClaimed);
                };
                if *current_fence != *fencing_token {
                    return Err(WorkError::StaleFence);
                }
                if current_caller != caller {
                    return Err(WorkError::WrongCaller);
                }
                if *expires_at <= *current_expiry {
                    return Err(WorkError::InvalidExpiry);
                }
                *current_expiry = *expires_at;
                self.0.revision = Some(*revision);
            }
            WorkEvent::Completed(WorkCompleted {
                scope,
                revision,
                fencing_token,
                caller,
                result_id,
                correlation,
                evidence,
            }) => {
                self.require_next(scope, *revision)?;
                let WorkPhase::Claimed {
                    offer_id,
                    role,
                    correlation: offer_correlation,
                    evidence: offer_evidence,
                    required_capabilities,
                    offer_budget,
                    fencing_token: current_fence,
                    caller: current_caller,
                    budget: claim_budget,
                    ..
                } = &self.0.phase
                else {
                    return Err(WorkError::NotClaimed);
                };
                if *current_fence != *fencing_token {
                    return Err(WorkError::StaleFence);
                }
                if current_caller != caller {
                    return Err(WorkError::WrongCaller);
                }
                self.0.revision = Some(*revision);
                self.0.phase = WorkPhase::Completed {
                    offer_id: offer_id.clone(),
                    role: role.clone(),
                    offer_correlation: offer_correlation.clone(),
                    offer_evidence: offer_evidence.clone(),
                    required_capabilities: required_capabilities.clone(),
                    offer_budget: *offer_budget,
                    claim_budget: Some(*claim_budget),
                    fencing_token: *fencing_token,
                    caller: caller.clone(),
                    result_id: result_id.clone(),
                    correlation: correlation.clone(),
                    evidence: evidence.clone(),
                };
            }
            WorkEvent::Cancelled(WorkCancelled {
                scope,
                revision,
                fencing_token,
                caller,
                failure,
            }) => {
                self.require_next(scope, *revision)?;
                let (offer_id, role) = match &self.0.phase {
                    WorkPhase::Offered { offer_id, role, .. } => {
                        if fencing_token.is_some() || caller.is_some() {
                            return Err(WorkError::Conflict);
                        }
                        (offer_id.clone(), role.clone())
                    }
                    WorkPhase::Claimed {
                        offer_id,
                        role,
                        fencing_token: current_fence,
                        caller: current_caller,
                        ..
                    } => {
                        if fencing_token.as_ref() != Some(current_fence) {
                            return Err(WorkError::StaleFence);
                        }
                        if caller.as_ref() != Some(current_caller) {
                            return Err(WorkError::WrongCaller);
                        }
                        (offer_id.clone(), role.clone())
                    }
                    WorkPhase::Missing => return Err(WorkError::MissingWork),
                    WorkPhase::Completed { .. } | WorkPhase::Cancelled { .. } => {
                        return Err(WorkError::AlreadyTerminal);
                    }
                };
                if let Some(failure) = failure {
                    self.require_private_failure(*failure, None)?;
                }
                self.0.revision = Some(*revision);
                self.0.phase = WorkPhase::Cancelled {
                    offer_id,
                    role,
                    fencing_token: *fencing_token,
                    caller: caller.clone(),
                    failure: *failure,
                };
            }
        }
        Ok(self)
    }
}

#[cfg(test)]
mod history_limit_tests;
