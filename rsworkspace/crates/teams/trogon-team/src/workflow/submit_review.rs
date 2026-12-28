use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, Events, Evolve, WritePrecondition};

use super::{
    AgentId, EvidenceRef, PanelId, PanelStatus, ReviewId, WorkflowError, WorkflowEvent, WorkflowPhase, WorkflowState,
    WorkflowStreamId,
    events::{PanelSatisfied, ReviewRecorded},
};

/// Records one required review. Quorum satisfaction unlocks dependent nodes.
#[derive(Debug, Clone)]
pub struct SubmitReview {
    stream: WorkflowStreamId,
    expected_revision: NonZeroU64,
    panel_id: PanelId,
    reviewer_id: AgentId,
    review_id: ReviewId,
    evidence: EvidenceRef,
}

impl SubmitReview {
    pub fn new(
        stream: WorkflowStreamId,
        expected_revision: NonZeroU64,
        panel_id: PanelId,
        reviewer_id: AgentId,
        review_id: ReviewId,
        evidence: EvidenceRef,
    ) -> Self {
        Self {
            stream,
            expected_revision,
            panel_id,
            reviewer_id,
            review_id,
            evidence,
        }
    }

    pub fn panel_id(&self) -> &PanelId {
        &self.panel_id
    }

    pub fn reviewer_id(&self) -> &AgentId {
        &self.reviewer_id
    }

    pub fn review_id(&self) -> &ReviewId {
        &self.review_id
    }
}

impl Decider for SubmitReview {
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
        let panel = plan.panel(&command.panel_id).ok_or(WorkflowError::UnknownPanel)?;
        if !panel.required_reviewers.iter().any(|id| id == &command.reviewer_id) {
            return Err(WorkflowError::MismatchedReviewer);
        }

        let WorkflowPhase::Open { panels, .. } = state.phase() else {
            return Err(WorkflowError::Cancelled);
        };
        match panels.get(&command.panel_id) {
            Some(PanelStatus::Active { reviews }) => {
                if let Some(recorded) = reviews.get(&command.reviewer_id) {
                    return Err(
                        if recorded.review_id == command.review_id && recorded.evidence == command.evidence {
                            WorkflowError::Idempotent
                        } else {
                            WorkflowError::Conflict
                        },
                    );
                }
            }
            Some(PanelStatus::Satisfied { .. }) => {
                return Err(state.matching_review(
                    &command.panel_id,
                    &command.reviewer_id,
                    &command.review_id,
                    &command.evidence,
                ));
            }
            Some(PanelStatus::Pending) => return Err(WorkflowError::PrerequisitesPending),
            None => return Err(WorkflowError::UnknownPanel),
        }

        let revision = state.next_revision(&command.stream, command.expected_revision)?;
        let recorded = WorkflowEvent::ReviewRecorded(ReviewRecorded {
            scope: command.stream.scope().clone(),
            revision,
            panel_id: command.panel_id.clone(),
            reviewer_id: command.reviewer_id.clone(),
            review_id: command.review_id.clone(),
            evidence: command.evidence.clone(),
        });
        let mut next = state.clone().evolve(&recorded)?;
        let mut rest = Vec::new();
        let mut head_revision = revision;
        if next.quorum_met(&command.panel_id)? {
            head_revision = head_revision.checked_add(1).ok_or(WorkflowError::InvalidRevision)?;
            WorkflowState::ensure_revision_within_limit(head_revision)?;
            let satisfied = WorkflowEvent::PanelSatisfied(PanelSatisfied {
                scope: command.stream.scope().clone(),
                revision: head_revision,
                panel_id: command.panel_id.clone(),
            });
            next = next.evolve(&satisfied)?;
            rest.push(satisfied);
        }
        rest.extend(next.collect_activations(command.stream.scope(), head_revision)?);
        Ok(Decision::events(Events::from_first(recorded, rest)))
    }
}
