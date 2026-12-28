use std::collections::BTreeMap;
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogon_decider::{Events, Evolve};

use super::{
    AgentId, Dependency, EvidenceRef, JobPlan, JobScope, PanelId, ResultId, ReviewId, StepId, WorkflowError,
    WorkflowEvent, WorkflowStreamId,
    events::{
        JobCancelled, JobOpened, PanelActivated, PanelSatisfied, ReviewRecorded, StepActivated, StepResultAccepted,
    },
    plan::validate_plan,
};

/// Durable snapshot of one workflow stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkflowSnapshot {
    pub scope: Option<JobScope>,
    pub revision: Option<u64>,
    pub phase: WorkflowPhase,
}

impl WorkflowSnapshot {
    /// True when replay left a nonempty open plan with every planned step
    /// completed and every planned panel satisfied. Cancelled history stays
    /// cancelled even when every node had finished before cancel.
    pub fn is_completed(&self) -> bool {
        let WorkflowPhase::Open { plan, steps, panels } = &self.phase else {
            return false;
        };
        if plan.steps.is_empty() && plan.panels.is_empty() {
            return false;
        }
        plan.steps
            .iter()
            .all(|step| matches!(steps.get(&step.id), Some(StepStatus::Completed { .. })))
            && plan
                .panels
                .iter()
                .all(|panel| matches!(panels.get(&panel.id), Some(PanelStatus::Satisfied { .. })))
    }
}

/// Lifecycle after replaying the ordered history.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum WorkflowPhase {
    #[default]
    Missing,
    Open {
        plan: JobPlan,
        steps: BTreeMap<StepId, StepStatus>,
        panels: BTreeMap<PanelId, PanelStatus>,
    },
    Cancelled {
        plan: JobPlan,
        steps: BTreeMap<StepId, StepStatus>,
        panels: BTreeMap<PanelId, PanelStatus>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum StepStatus {
    Pending,
    Active,
    Completed {
        agent_id: AgentId,
        result_id: ResultId,
        evidence: EvidenceRef,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PanelStatus {
    Pending,
    Active { reviews: BTreeMap<AgentId, RecordedReview> },
    Satisfied { reviews: BTreeMap<AgentId, RecordedReview> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedReview {
    pub review_id: ReviewId,
    pub evidence: EvidenceRef,
}

/// Replay of a single job's pipeline and review history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowState(WorkflowSnapshot);

impl WorkflowState {
    pub fn snapshot(&self) -> &WorkflowSnapshot {
        &self.0
    }

    pub fn from_snapshot(snapshot: WorkflowSnapshot) -> Self {
        Self(snapshot)
    }

    pub fn phase(&self) -> &WorkflowPhase {
        &self.0.phase
    }

    pub fn revision(&self) -> Option<u64> {
        self.0.revision
    }

    pub fn replay(stream: &WorkflowStreamId, events: &[WorkflowEvent]) -> Result<Self, WorkflowError> {
        let state = events.iter().try_fold(Self::default(), Self::evolve)?;
        if !events.is_empty() && state.0.scope.as_ref() != Some(stream.scope()) {
            return Err(WorkflowError::WrongStream);
        }
        Ok(state)
    }

    pub(super) fn require_missing(&self) -> Result<(), WorkflowError> {
        match self.0.phase {
            WorkflowPhase::Missing => Ok(()),
            _ => Err(WorkflowError::AlreadyOpened),
        }
    }

    fn require_scope(&self, scope: &JobScope) -> Result<(), WorkflowError> {
        match &self.0.scope {
            Some(current) if current == scope => Ok(()),
            Some(_) => Err(WorkflowError::WrongStream),
            None => Err(WorkflowError::MissingJob),
        }
    }

    fn require_next(&self, scope: &JobScope, revision: u64) -> Result<(), WorkflowError> {
        self.require_scope(scope)?;
        let current = self.0.revision.ok_or(WorkflowError::InvalidSnapshot)?;
        let next = current.checked_add(1).ok_or(WorkflowError::InvalidRevision)?;
        if revision > super::WORKFLOW_HISTORY_LIMIT.get() {
            return Err(WorkflowError::HistoryLimit);
        }
        if revision != next {
            return Err(WorkflowError::InvalidRevision);
        }
        Ok(())
    }

    pub(super) fn next_revision(&self, stream: &WorkflowStreamId, expected: NonZeroU64) -> Result<u64, WorkflowError> {
        self.require_scope(stream.scope())?;
        let current = self.0.revision.ok_or(WorkflowError::InvalidSnapshot)?;
        if current != expected.get() {
            return Err(WorkflowError::StaleRevision);
        }
        if expected >= super::WORKFLOW_HISTORY_LIMIT {
            return Err(WorkflowError::HistoryLimit);
        }
        current.checked_add(1).ok_or(WorkflowError::InvalidRevision)
    }

    pub(super) fn ensure_revision_within_limit(revision: u64) -> Result<(), WorkflowError> {
        if revision > super::WORKFLOW_HISTORY_LIMIT.get() {
            Err(WorkflowError::HistoryLimit)
        } else {
            Ok(())
        }
    }

    pub(super) fn matching_open(&self, plan: &JobPlan) -> WorkflowError {
        match &self.0.phase {
            WorkflowPhase::Open { plan: current, .. } | WorkflowPhase::Cancelled { plan: current, .. } => {
                if current == plan {
                    WorkflowError::Idempotent
                } else if current.request_id == plan.request_id {
                    WorkflowError::Conflict
                } else {
                    WorkflowError::AlreadyOpened
                }
            }
            WorkflowPhase::Missing => WorkflowError::MissingJob,
        }
    }

    pub(super) fn matching_result(
        &self,
        step_id: &StepId,
        agent_id: &AgentId,
        result_id: &ResultId,
        evidence: &EvidenceRef,
    ) -> WorkflowError {
        let Some(steps) = self.steps() else {
            return match self.0.phase {
                WorkflowPhase::Cancelled { .. } => WorkflowError::Cancelled,
                WorkflowPhase::Missing => WorkflowError::MissingJob,
                WorkflowPhase::Open { .. } => unreachable!(),
            };
        };
        match steps.get(step_id) {
            Some(StepStatus::Completed {
                agent_id: current_agent,
                result_id: current_result,
                evidence: current_evidence,
            }) => {
                if current_agent == agent_id && current_result == result_id && current_evidence == evidence {
                    WorkflowError::Idempotent
                } else {
                    WorkflowError::DuplicateResult
                }
            }
            Some(StepStatus::Active) => WorkflowError::Conflict,
            Some(StepStatus::Pending) => WorkflowError::PrerequisitesPending,
            None => WorkflowError::UnknownStep,
        }
    }

    pub(super) fn matching_review(
        &self,
        panel_id: &PanelId,
        reviewer_id: &AgentId,
        review_id: &ReviewId,
        evidence: &EvidenceRef,
    ) -> WorkflowError {
        let Some(panels) = self.panels() else {
            return match self.0.phase {
                WorkflowPhase::Cancelled { .. } => WorkflowError::Cancelled,
                WorkflowPhase::Missing => WorkflowError::MissingJob,
                WorkflowPhase::Open { .. } => unreachable!(),
            };
        };
        match panels.get(panel_id) {
            Some(PanelStatus::Active { reviews } | PanelStatus::Satisfied { reviews }) => {
                match reviews.get(reviewer_id) {
                    Some(recorded) if recorded.review_id == *review_id && recorded.evidence == *evidence => {
                        WorkflowError::Idempotent
                    }
                    Some(_) => WorkflowError::Conflict,
                    None => WorkflowError::Conflict,
                }
            }
            Some(PanelStatus::Pending) => WorkflowError::PrerequisitesPending,
            None => WorkflowError::UnknownPanel,
        }
    }

    fn steps(&self) -> Option<&BTreeMap<StepId, StepStatus>> {
        match &self.0.phase {
            WorkflowPhase::Open { steps, .. } | WorkflowPhase::Cancelled { steps, .. } => Some(steps),
            WorkflowPhase::Missing => None,
        }
    }

    fn panels(&self) -> Option<&BTreeMap<PanelId, PanelStatus>> {
        match &self.0.phase {
            WorkflowPhase::Open { panels, .. } | WorkflowPhase::Cancelled { panels, .. } => Some(panels),
            WorkflowPhase::Missing => None,
        }
    }

    pub(super) fn open_plan(&self) -> Result<&JobPlan, WorkflowError> {
        match &self.0.phase {
            WorkflowPhase::Open { plan, .. } => Ok(plan),
            WorkflowPhase::Cancelled { .. } => Err(WorkflowError::Cancelled),
            WorkflowPhase::Missing => Err(WorkflowError::MissingJob),
        }
    }

    pub(super) fn dependency_satisfied(
        steps: &BTreeMap<StepId, StepStatus>,
        panels: &BTreeMap<PanelId, PanelStatus>,
        dependency: &Dependency,
    ) -> bool {
        match dependency {
            Dependency::Step(id) => matches!(steps.get(id), Some(StepStatus::Completed { .. })),
            Dependency::Panel(id) => matches!(panels.get(id), Some(PanelStatus::Satisfied { .. })),
        }
    }

    pub(super) fn prerequisites_met(
        steps: &BTreeMap<StepId, StepStatus>,
        panels: &BTreeMap<PanelId, PanelStatus>,
        depends_on: &[Dependency],
    ) -> bool {
        depends_on
            .iter()
            .all(|dependency| Self::dependency_satisfied(steps, panels, dependency))
    }

    /// Emits activations for every pending node whose barriers are already satisfied.
    pub(super) fn collect_activations(
        &self,
        scope: &JobScope,
        starting_revision: u64,
    ) -> Result<Vec<WorkflowEvent>, WorkflowError> {
        let WorkflowPhase::Open { plan, steps, panels } = &self.0.phase else {
            return Ok(Vec::new());
        };

        let mut revision = starting_revision;
        let mut events = Vec::new();
        for step in &plan.steps {
            if matches!(steps.get(&step.id), Some(StepStatus::Pending))
                && Self::prerequisites_met(steps, panels, &step.depends_on)
            {
                revision = revision.checked_add(1).ok_or(WorkflowError::InvalidRevision)?;
                Self::ensure_revision_within_limit(revision)?;
                events.push(WorkflowEvent::StepActivated(StepActivated {
                    scope: scope.clone(),
                    revision,
                    step_id: step.id.clone(),
                }));
            }
        }
        for panel in &plan.panels {
            if matches!(panels.get(&panel.id), Some(PanelStatus::Pending))
                && Self::prerequisites_met(steps, panels, &panel.depends_on)
            {
                revision = revision.checked_add(1).ok_or(WorkflowError::InvalidRevision)?;
                Self::ensure_revision_within_limit(revision)?;
                events.push(WorkflowEvent::PanelActivated(PanelActivated {
                    scope: scope.clone(),
                    revision,
                    panel_id: panel.id.clone(),
                }));
            }
        }
        Ok(events)
    }

    pub(super) fn quorum_met(&self, panel_id: &PanelId) -> Result<bool, WorkflowError> {
        let WorkflowPhase::Open { plan, panels, .. } = &self.0.phase else {
            return Err(WorkflowError::MissingJob);
        };
        let panel = plan.panel(panel_id).ok_or(WorkflowError::UnknownPanel)?;
        match panels.get(panel_id) {
            Some(PanelStatus::Active { reviews }) => Ok(reviews.len() >= panel.quorum.get() as usize),
            Some(PanelStatus::Satisfied { .. }) => Ok(true),
            Some(PanelStatus::Pending) => Ok(false),
            None => Err(WorkflowError::UnknownPanel),
        }
    }
}

/// Builds the initial open batch: JobOpened plus activations for roots.
pub(super) fn open_events(scope: JobScope, plan: JobPlan) -> Result<Events<WorkflowEvent>, WorkflowError> {
    validate_plan(&plan)?;
    let opened = WorkflowEvent::Opened(JobOpened {
        scope: scope.clone(),
        revision: 1,
        plan,
    });
    let state = WorkflowState::default().evolve(&opened)?;
    let activations = state.collect_activations(&scope, 1)?;
    Ok(Events::from_first(opened, activations))
}

impl Evolve<WorkflowEvent> for WorkflowState {
    type Error = WorkflowError;

    fn evolve(mut self, event: &WorkflowEvent) -> Result<Self, WorkflowError> {
        match event {
            WorkflowEvent::Opened(JobOpened { scope, revision, plan }) => {
                self.require_missing()?;
                validate_plan(plan)?;
                if *revision != 1 {
                    return Err(WorkflowError::InvalidRevision);
                }
                let mut steps = BTreeMap::new();
                for step in &plan.steps {
                    steps.insert(step.id.clone(), StepStatus::Pending);
                }
                let mut panels = BTreeMap::new();
                for panel in &plan.panels {
                    panels.insert(panel.id.clone(), PanelStatus::Pending);
                }
                self.0.scope = Some(scope.clone());
                self.0.revision = Some(*revision);
                self.0.phase = WorkflowPhase::Open {
                    plan: plan.clone(),
                    steps,
                    panels,
                };
            }
            WorkflowEvent::StepActivated(StepActivated {
                scope,
                revision,
                step_id,
            }) => {
                self.require_next(scope, *revision)?;
                let WorkflowPhase::Open { plan, steps, panels } = &mut self.0.phase else {
                    return Err(WorkflowError::MissingJob);
                };
                let step = plan.step(step_id).ok_or(WorkflowError::UnknownStep)?;
                if !Self::prerequisites_met(steps, panels, &step.depends_on) {
                    return Err(WorkflowError::PrerequisitesPending);
                }
                match steps.get(step_id) {
                    Some(StepStatus::Pending) => {
                        steps.insert(step_id.clone(), StepStatus::Active);
                    }
                    Some(StepStatus::Active | StepStatus::Completed { .. }) => {
                        return Err(WorkflowError::Conflict);
                    }
                    None => return Err(WorkflowError::UnknownStep),
                }
                self.0.revision = Some(*revision);
            }
            WorkflowEvent::PanelActivated(PanelActivated {
                scope,
                revision,
                panel_id,
            }) => {
                self.require_next(scope, *revision)?;
                let WorkflowPhase::Open { plan, steps, panels } = &mut self.0.phase else {
                    return Err(WorkflowError::MissingJob);
                };
                let panel = plan.panel(panel_id).ok_or(WorkflowError::UnknownPanel)?;
                if !Self::prerequisites_met(steps, panels, &panel.depends_on) {
                    return Err(WorkflowError::PrerequisitesPending);
                }
                match panels.get(panel_id) {
                    Some(PanelStatus::Pending) => {
                        panels.insert(
                            panel_id.clone(),
                            PanelStatus::Active {
                                reviews: BTreeMap::new(),
                            },
                        );
                    }
                    Some(PanelStatus::Active { .. } | PanelStatus::Satisfied { .. }) => {
                        return Err(WorkflowError::Conflict);
                    }
                    None => return Err(WorkflowError::UnknownPanel),
                }
                self.0.revision = Some(*revision);
            }
            WorkflowEvent::StepResultAccepted(StepResultAccepted {
                scope,
                revision,
                step_id,
                agent_id,
                result_id,
                evidence,
            }) => {
                self.require_next(scope, *revision)?;
                let WorkflowPhase::Open { plan, steps, .. } = &mut self.0.phase else {
                    return Err(WorkflowError::MissingJob);
                };
                let step = plan.step(step_id).ok_or(WorkflowError::UnknownStep)?;
                if &step.assignee != agent_id {
                    return Err(WorkflowError::WrongAssignee);
                }
                match steps.get(step_id) {
                    Some(StepStatus::Active) => {
                        steps.insert(
                            step_id.clone(),
                            StepStatus::Completed {
                                agent_id: agent_id.clone(),
                                result_id: result_id.clone(),
                                evidence: evidence.clone(),
                            },
                        );
                    }
                    Some(StepStatus::Completed { .. }) => return Err(WorkflowError::DuplicateResult),
                    Some(StepStatus::Pending) => return Err(WorkflowError::PrerequisitesPending),
                    None => return Err(WorkflowError::UnknownStep),
                }
                self.0.revision = Some(*revision);
            }
            WorkflowEvent::ReviewRecorded(ReviewRecorded {
                scope,
                revision,
                panel_id,
                reviewer_id,
                review_id,
                evidence,
            }) => {
                self.require_next(scope, *revision)?;
                let WorkflowPhase::Open { plan, panels, .. } = &mut self.0.phase else {
                    return Err(WorkflowError::MissingJob);
                };
                let panel = plan.panel(panel_id).ok_or(WorkflowError::UnknownPanel)?;
                if !panel.required_reviewers.iter().any(|id| id == reviewer_id) {
                    return Err(WorkflowError::MismatchedReviewer);
                }
                match panels.get_mut(panel_id) {
                    Some(PanelStatus::Active { reviews }) => {
                        if reviews.values().any(|record| record.review_id == *review_id) {
                            return Err(WorkflowError::Conflict);
                        }
                        if reviews.contains_key(reviewer_id) {
                            return Err(WorkflowError::Conflict);
                        }
                        reviews.insert(
                            reviewer_id.clone(),
                            RecordedReview {
                                review_id: review_id.clone(),
                                evidence: evidence.clone(),
                            },
                        );
                    }
                    Some(PanelStatus::Satisfied { .. }) => return Err(WorkflowError::Conflict),
                    Some(PanelStatus::Pending) => return Err(WorkflowError::PrerequisitesPending),
                    None => return Err(WorkflowError::UnknownPanel),
                }
                self.0.revision = Some(*revision);
            }
            WorkflowEvent::PanelSatisfied(PanelSatisfied {
                scope,
                revision,
                panel_id,
            }) => {
                self.require_next(scope, *revision)?;
                let WorkflowPhase::Open { plan, panels, .. } = &mut self.0.phase else {
                    return Err(WorkflowError::MissingJob);
                };
                let panel = plan.panel(panel_id).ok_or(WorkflowError::UnknownPanel)?;
                match panels.get(panel_id) {
                    Some(PanelStatus::Active { reviews }) => {
                        if reviews.len() < panel.quorum.get() as usize {
                            return Err(WorkflowError::PrerequisitesPending);
                        }
                        let reviews = reviews.clone();
                        panels.insert(panel_id.clone(), PanelStatus::Satisfied { reviews });
                    }
                    Some(PanelStatus::Satisfied { .. }) => return Err(WorkflowError::Conflict),
                    Some(PanelStatus::Pending) => return Err(WorkflowError::PrerequisitesPending),
                    None => return Err(WorkflowError::UnknownPanel),
                }
                self.0.revision = Some(*revision);
            }
            WorkflowEvent::Cancelled(JobCancelled { scope, revision }) => {
                self.require_next(scope, *revision)?;
                let WorkflowPhase::Open { plan, steps, panels } =
                    std::mem::replace(&mut self.0.phase, WorkflowPhase::Missing)
                else {
                    return Err(WorkflowError::MissingJob);
                };
                self.0.revision = Some(*revision);
                self.0.phase = WorkflowPhase::Cancelled { plan, steps, panels };
            }
        }
        Ok(self)
    }
}

#[cfg(test)]
mod history_limit_tests;
