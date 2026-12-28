use serde::{Deserialize, Serialize};

use super::{AgentId, EvidenceRef, JobPlan, JobScope, PanelId, ResultId, ReviewId, StepId};

/// Ordered history of one pipeline and review-panel job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum WorkflowEvent {
    Opened(JobOpened),
    StepActivated(StepActivated),
    PanelActivated(PanelActivated),
    StepResultAccepted(StepResultAccepted),
    ReviewRecorded(ReviewRecorded),
    PanelSatisfied(PanelSatisfied),
    Cancelled(JobCancelled),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobOpened {
    pub scope: JobScope,
    pub revision: u64,
    pub plan: JobPlan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepActivated {
    pub scope: JobScope,
    pub revision: u64,
    pub step_id: StepId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelActivated {
    pub scope: JobScope,
    pub revision: u64,
    pub panel_id: PanelId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepResultAccepted {
    pub scope: JobScope,
    pub revision: u64,
    pub step_id: StepId,
    pub agent_id: AgentId,
    pub result_id: ResultId,
    pub evidence: EvidenceRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRecorded {
    pub scope: JobScope,
    pub revision: u64,
    pub panel_id: PanelId,
    pub reviewer_id: AgentId,
    pub review_id: ReviewId,
    pub evidence: EvidenceRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelSatisfied {
    pub scope: JobScope,
    pub revision: u64,
    pub panel_id: PanelId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCancelled {
    pub scope: JobScope,
    pub revision: u64,
}

impl WorkflowEvent {
    pub fn revision(&self) -> u64 {
        match self {
            Self::Opened(event) => event.revision,
            Self::StepActivated(event) => event.revision,
            Self::PanelActivated(event) => event.revision,
            Self::StepResultAccepted(event) => event.revision,
            Self::ReviewRecorded(event) => event.revision,
            Self::PanelSatisfied(event) => event.revision,
            Self::Cancelled(event) => event.revision,
        }
    }
}
