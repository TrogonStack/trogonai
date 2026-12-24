use crate::issue::{Issue, IssueStatus};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusDescriptor {
    pub id: u32,
    pub name: String,
    pub category: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusStepDescriptor {
    pub id: String,
    pub name: String,
    pub base_status: u32,
    pub category: String,
    pub position: u32,
}

impl From<&IssueStatus> for StatusDescriptor {
    fn from(status: &IssueStatus) -> Self {
        // IDs are the stable IssueStatus protobuf discriminants.
        let (id, name) = match status {
            IssueStatus::Backlog => (1, "Backlog"),
            IssueStatus::Todo => (2, "Todo"),
            IssueStatus::InProgress => (3, "In progress"),
            IssueStatus::InReview => (4, "In review"),
            IssueStatus::Done => (5, "Done"),
            IssueStatus::NotPlanned => (6, "Not planned"),
            IssueStatus::Duplicate { .. } => (7, "Duplicate"),
        };
        Self {
            id,
            name: name.into(),
            category: status.category().into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousReason {
    pub from: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusChange {
    pub from: Option<StatusDescriptor>,
    pub to: StatusDescriptor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_step: Option<StatusStepDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_step: Option<StatusStepDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_state_reason: Option<PreviousReason>,
}

impl StatusChange {
    pub fn capture(previous: Option<&Issue>, next: &Issue) -> Option<Self> {
        Self::capture_with_steps(previous, next, None, None)
    }

    pub fn capture_with_steps(
        previous: Option<&Issue>,
        next: &Issue,
        from_step: Option<StatusStepDescriptor>,
        to_step: Option<StatusStepDescriptor>,
    ) -> Option<Self> {
        let from = previous.map(|issue| StatusDescriptor::from(&issue.data.status));
        let to = StatusDescriptor::from(&next.data.status);
        let same_step = from_step
            .as_ref()
            .zip(to_step.as_ref())
            .is_some_and(|(from, to)| from.id == to.id);
        if from.as_ref().is_some_and(|value| value.id == to.id) && (from_step.is_none() || same_step) {
            return None;
        }
        let prior_reason = previous.and_then(Issue::state_reason);
        let next_reason = next.state_reason();
        Some(Self {
            from,
            to,
            from_step,
            to_step,
            previous_state: previous
                .filter(|prior| prior.is_open() != next.is_open())
                .map(|prior| if prior.is_open() { "open" } else { "closed" }.into()),
            previous_state_reason: (previous.is_some() && prior_reason != next_reason).then(|| PreviousReason {
                from: prior_reason.map(str::to_owned),
            }),
        })
    }
}
