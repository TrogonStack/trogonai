use std::collections::BTreeSet;
use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    Budget, CallerId, CapabilityId, FencingToken, PrivateRecipient, RoleId, UnixMillis, WorkError, WorkEvent,
    WorkPhase, WorkState, WorkStreamId, events::WorkClaimed,
};

/// Inputs for [`ClaimWork`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct ClaimWorkParams {
    pub stream: WorkStreamId,
    pub expected_revision: NonZeroU64,
    pub caller: CallerId,
    pub role: RoleId,
    pub live_roles: BTreeSet<RoleId>,
    pub capabilities: BTreeSet<CapabilityId>,
    pub capacity: Budget,
    pub budget: Budget,
    pub now: UnixMillis,
    pub expires_at: UnixMillis,
}

/// Claims offered work for one authorized caller. Expiry allows a later reassignment.
#[derive(Debug, Clone)]
pub struct ClaimWork {
    params: ClaimWorkParams,
    private_recipient: Option<PrivateRecipient>,
}

impl ClaimWork {
    pub fn new(params: ClaimWorkParams) -> Self {
        Self {
            params,
            private_recipient: None,
        }
    }

    pub fn with_private_recipient(mut self, recipient: PrivateRecipient) -> Self {
        self.private_recipient = Some(recipient);
        self
    }

    pub fn caller(&self) -> &CallerId {
        &self.params.caller
    }

    pub fn role(&self) -> &RoleId {
        &self.params.role
    }

    pub fn private_recipient(&self) -> Option<&PrivateRecipient> {
        self.private_recipient.as_ref()
    }
}

impl Decider for ClaimWork {
    type StreamId = WorkStreamId;
    type State = WorkState;
    type Event = WorkEvent;
    type DecideError = WorkError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.params.stream
    }

    fn decide(state: &WorkState, command: &Self) -> Result<Decision<Self>, WorkError> {
        let params = &command.params;
        if params.expires_at <= params.now {
            return Err(WorkError::InvalidExpiry);
        }
        if !params.live_roles.contains(&params.role) {
            return Err(WorkError::WrongRole);
        }
        if params.budget > params.capacity {
            return Err(WorkError::BudgetExceeded);
        }

        require_private_claim(state.private_recipient(), command)?;

        let (required_capabilities, fencing_token) = match state.phase() {
            WorkPhase::Offered {
                role,
                required_capabilities,
                budget,
                ..
            } => {
                if role != &params.role {
                    return Err(WorkError::WrongRole);
                }
                if params.budget > *budget {
                    return Err(WorkError::BudgetExceeded);
                }
                (required_capabilities.clone(), FencingToken::INITIAL)
            }
            WorkPhase::Claimed {
                role,
                required_capabilities,
                offer_budget,
                fencing_token,
                expires_at,
                ..
            } => {
                if role != &params.role {
                    return Err(WorkError::WrongRole);
                }
                if params.budget > *offer_budget {
                    return Err(WorkError::BudgetExceeded);
                }
                if *expires_at > params.now {
                    return Err(WorkError::ClaimHeld);
                }
                (required_capabilities.clone(), fencing_token.next()?)
            }
            WorkPhase::Missing => return Err(WorkError::MissingWork),
            WorkPhase::Completed { .. } | WorkPhase::Cancelled { .. } => {
                return Err(WorkError::AlreadyTerminal);
            }
        };

        for required in &required_capabilities {
            if !params.capabilities.contains(required) {
                return Err(WorkError::MissingCapability);
            }
        }
        let revision = state.next_revision(&params.stream, params.expected_revision)?;
        Ok(Decision::event(WorkEvent::Claimed(WorkClaimed {
            scope: params.stream.scope().clone(),
            revision,
            fencing_token,
            caller: params.caller.clone(),
            role: params.role.clone(),
            capabilities: params.capabilities.iter().cloned().collect(),
            budget: params.budget,
            expires_at: params.expires_at,
        })))
    }
}

fn require_private_claim(bound: Option<&PrivateRecipient>, command: &ClaimWork) -> Result<(), WorkError> {
    match bound {
        Some(bound) => {
            let Some(claimed) = command.private_recipient.as_ref() else {
                return Err(WorkError::WrongCaller);
            };
            if claimed != bound || command.params.caller != *bound.caller() {
                return Err(WorkError::WrongCaller);
            }
            Ok(())
        }
        None => Ok(()),
    }
}
