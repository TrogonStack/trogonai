use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, Events, Evolve, WritePrecondition};

use super::{
    AgentId, EvidenceRef, ResultId, StepId, StepStatus, WorkflowError, WorkflowEvent, WorkflowPhase, WorkflowState,
    WorkflowStreamId, events::StepResultAccepted,
};

/// Accepts the assigned Agent's result for an active step and unlocks dependents.
#[derive(Debug, Clone)]
pub struct SubmitStepResult {
    stream: WorkflowStreamId,
    expected_revision: NonZeroU64,
    step_id: StepId,
    agent_id: AgentId,
    result_id: ResultId,
    evidence: EvidenceRef,
}

impl SubmitStepResult {
    pub fn new(
        stream: WorkflowStreamId,
        expected_revision: NonZeroU64,
        step_id: StepId,
        agent_id: AgentId,
        result_id: ResultId,
        evidence: EvidenceRef,
    ) -> Self {
        Self {
            stream,
            expected_revision,
            step_id,
            agent_id,
            result_id,
            evidence,
        }
    }

    pub fn step_id(&self) -> &StepId {
        &self.step_id
    }

    pub fn agent_id(&self) -> &AgentId {
        &self.agent_id
    }

    pub fn result_id(&self) -> &ResultId {
        &self.result_id
    }
}

impl Decider for SubmitStepResult {
    type StreamId = WorkflowStreamId;
    type State = WorkflowState;
    type Event = WorkflowEvent;
    type DecideError = WorkflowError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &WorkflowState, command: &Self) -> Result<Decision<Self>, WorkflowError> {
        let plan = state.open_plan()?;
        let step = plan.step(&command.step_id).ok_or(WorkflowError::UnknownStep)?;
        if step.assignee != command.agent_id {
            return Err(WorkflowError::WrongAssignee);
        }

        let WorkflowPhase::Open { steps, .. } = state.phase() else {
            return Err(WorkflowError::Cancelled);
        };
        match steps.get(&command.step_id) {
            Some(StepStatus::Completed { .. }) => {
                return Err(state.matching_result(
                    &command.step_id,
                    &command.agent_id,
                    &command.result_id,
                    &command.evidence,
                ));
            }
            Some(StepStatus::Active) => {}
            Some(StepStatus::Pending) => return Err(WorkflowError::PrerequisitesPending),
            None => return Err(WorkflowError::UnknownStep),
        }

        let revision = state.next_revision(&command.stream, command.expected_revision)?;
        let accepted = WorkflowEvent::StepResultAccepted(StepResultAccepted {
            scope: command.stream.scope().clone(),
            revision,
            step_id: command.step_id.clone(),
            agent_id: command.agent_id.clone(),
            result_id: command.result_id.clone(),
            evidence: command.evidence.clone(),
        });
        let next = state.clone().evolve(&accepted)?;
        let activations = next.collect_activations(command.stream.scope(), revision)?;
        Ok(Decision::events(Events::from_first(accepted, activations)))
    }
}
