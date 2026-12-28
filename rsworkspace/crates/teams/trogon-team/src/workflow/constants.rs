use std::num::NonZeroU64;

/// Maximum durable events for one workflow stream. Writes that would exceed it fail.
pub const WORKFLOW_HISTORY_LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(16_383);

pub(super) const OPENED: &str = "trogonai.teams.workflow.v1alpha1.JobOpened";
pub(super) const STEP_ACTIVATED: &str = "trogonai.teams.workflow.v1alpha1.StepActivated";
pub(super) const PANEL_ACTIVATED: &str = "trogonai.teams.workflow.v1alpha1.PanelActivated";
pub(super) const STEP_RESULT: &str = "trogonai.teams.workflow.v1alpha1.StepResultAccepted";
pub(super) const REVIEW: &str = "trogonai.teams.workflow.v1alpha1.ReviewRecorded";
pub(super) const PANEL_SATISFIED: &str = "trogonai.teams.workflow.v1alpha1.PanelSatisfied";
pub(super) const CANCELLED: &str = "trogonai.teams.workflow.v1alpha1.JobCancelled";
