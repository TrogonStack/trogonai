use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::{
    CallerId, CorrelationId, EvidenceRef, FencingToken, ResultId, UnixMillis, WorkError, WorkEvent, WorkPhase,
    WorkState, WorkStreamId, events::WorkCompleted,
};

/// Inputs for [`CompleteWork`], supplied by the trusted host.
#[derive(Debug, Clone)]
pub struct CompleteWorkParams {
    pub stream: WorkStreamId,
    pub expected_revision: NonZeroU64,
    pub fencing_token: FencingToken,
    pub caller: CallerId,
    pub result_id: ResultId,
    pub correlation: CorrelationId,
    pub evidence: EvidenceRef,
    pub now: UnixMillis,
}

/// Commits a result under the live fencing token. Late results after reassignment fail.
#[derive(Debug, Clone)]
pub struct CompleteWork {
    params: CompleteWorkParams,
}

impl CompleteWork {
    pub fn new(params: CompleteWorkParams) -> Self {
        Self { params }
    }

    pub fn caller(&self) -> &CallerId {
        &self.params.caller
    }

    pub fn fencing_token(&self) -> FencingToken {
        self.params.fencing_token
    }

    pub fn result_id(&self) -> &ResultId {
        &self.params.result_id
    }
}

impl Decider for CompleteWork {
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
        match state.phase() {
            WorkPhase::Completed { .. } => {
                return Err(state.matching_completion(
                    params.fencing_token,
                    &params.caller,
                    &params.result_id,
                    &params.correlation,
                    &params.evidence,
                ));
            }
            WorkPhase::Claimed {
                fencing_token,
                caller,
                expires_at,
                ..
            } => {
                if *fencing_token != params.fencing_token {
                    return Err(WorkError::StaleFence);
                }
                if caller != &params.caller {
                    return Err(WorkError::WrongCaller);
                }
                if *expires_at <= params.now {
                    return Err(WorkError::ClaimExpired);
                }
            }
            WorkPhase::Missing | WorkPhase::Offered { .. } => return Err(WorkError::NotClaimed),
            WorkPhase::Cancelled { .. } => return Err(WorkError::AlreadyTerminal),
        }
        let revision = state.next_revision(&params.stream, params.expected_revision)?;
        Ok(Decision::event(WorkEvent::Completed(WorkCompleted {
            scope: params.stream.scope().clone(),
            revision,
            fencing_token: params.fencing_token,
            caller: params.caller.clone(),
            result_id: params.result_id.clone(),
            correlation: params.correlation.clone(),
            evidence: params.evidence.clone(),
        })))
    }
}
