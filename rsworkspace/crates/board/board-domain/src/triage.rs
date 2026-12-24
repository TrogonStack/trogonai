//! Shared intake queue entries and their single durable disposition.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageState {
    Pending,
    Snoozed,
    Accepted,
    Declined,
    Duplicate,
}

impl TriageState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Snoozed => "snoozed",
            Self::Accepted => "accepted",
            Self::Declined => "declined",
            Self::Duplicate => "duplicate",
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::Pending | Self::Snoozed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageDecision {
    pub outcome: TriageState,
    pub classification: Option<String>,
    pub assignee: Option<String>,
    pub reason: Option<String>,
    pub duplicate_of: Option<String>,
    pub decided_by: String,
    pub decided_at_ms: u64,
    pub issue_revision: Option<u64>,
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageEntry {
    pub id: String,
    pub issue_id: String,
    pub revision: u64,
    pub form_id: String,
    pub form_revision: u64,
    pub submission_id: String,
    pub rule_id: Option<String>,
    pub requested_reviewer: Option<String>,
    pub reviewer: Option<String>,
    pub state: TriageState,
    pub snoozed_until_ms: Option<u64>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub decision: Option<TriageDecision>,
}

impl TriageEntry {
    /// A snoozed entry returns to the active queue at its due time.
    pub fn effective_state(&self, now_ms: u64) -> TriageState {
        match self.state {
            TriageState::Snoozed if self.snoozed_until_ms.is_some_and(|until| until <= now_ms) => TriageState::Pending,
            state => state,
        }
    }

    pub fn is_pending_at(&self, now_ms: u64) -> bool {
        self.effective_state(now_ms) == TriageState::Pending
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TriageError {
    #[error("triage entry not found")]
    Missing,
    #[error("triage entry revision changed")]
    RevisionConflict,
    #[error("triage entry already decided")]
    AlreadyDecided,
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("triage access denied")]
    Denied,
    #[error(transparent)]
    Issue(#[from] crate::issue::IssueError),
}
