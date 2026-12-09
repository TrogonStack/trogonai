use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, de::Error};
use std::collections::{BTreeMap, BTreeSet};

fn binary<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    STANDARD.decode(String::deserialize(d)?).map_err(D::Error::custom)
}

#[derive(Clone, Default, Deserialize)]
pub(super) struct Assignments {
    pub(super) issue_type: Option<String>,
    pub(super) fields: BTreeMap<String, FieldValue>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(rename_all = "snake_case")]
pub(super) enum IssueStatus {
    #[default]
    Backlog,
    Todo,
    InProgress,
    InReview,
    Done,
    NotPlanned,
    Duplicate {
        canonical: String,
    },
}

#[derive(Deserialize, Clone)]
pub(super) struct Attachment {
    pub(super) number: u32,
    pub(super) name: String,
    pub(super) size: u32,
}

#[derive(Deserialize, Clone)]
pub(super) struct NewIssue {
    #[serde(default)]
    pub(super) tenant: Assignments,
    pub(super) channel: String,
    pub(super) title: String,
    #[serde(default)]
    pub(super) body: String,
    #[serde(default)]
    pub(super) status: IssueStatus,
    #[serde(default)]
    pub(super) assignees: BTreeSet<String>,
    #[serde(default)]
    pub(super) labels: BTreeSet<String>,
    pub(super) issue_type: Option<String>,
    pub(super) milestone: Option<String>,
    #[serde(default)]
    pub(super) fields: BTreeMap<String, FieldValue>,
}

#[derive(Deserialize, Clone)]
pub(super) struct Issue {
    #[serde(default)]
    pub(super) silent_mentions: BTreeSet<String>,
    #[serde(default)]
    pub(super) attachments: Vec<Attachment>,
    #[serde(default)]
    pub(super) attachment_origin: Option<String>,
    pub(super) id: String,
    pub(super) number: u64,
    pub(super) revision: u64,
    #[serde(default)]
    pub(super) pinned: bool,
    pub(super) author: String,
    pub(super) created_at_ms: u64,
    pub(super) updated_at_ms: u64,
    #[serde(default)]
    pub(super) reopened_at_ms: Option<u64>,
    #[serde(flatten)]
    pub(super) data: NewIssue,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub(super) enum FieldValue {
    Text(String),
    Number(f64),
    Date(String),
    SingleSelect(String),
    MultiSelect(BTreeSet<String>),
}

#[derive(Deserialize, Clone)]
pub(super) struct StatusDescriptor {
    pub(super) id: u32,
    pub(super) name: String,
    pub(super) category: String,
}

#[derive(Deserialize, Clone)]
pub(super) struct StatusChange {
    pub(super) from: Option<StatusDescriptor>,
    pub(super) to: StatusDescriptor,
    #[serde(default)]
    pub(super) previous_state: Option<String>,
    #[serde(default)]
    pub(super) previous_state_reason: Option<PreviousReason>,
}

#[derive(Deserialize, Clone)]
pub(super) struct PreviousReason {
    pub(super) from: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub(super) enum Principal {
    Person(String),
    Workload(String),
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub(super) enum Definition {
    Label { color: String },
    IssueType { color: String },
    Milestone { closed: bool, due_on: Option<String> },
    Field(FieldRule),
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub(super) enum FieldRule {
    Text { max_length: Option<u32> },
    Number { minimum: Option<f64>, maximum: Option<f64> },
    Date,
    SingleSelect { options: Vec<String> },
    MultiSelect { options: Vec<String> },
}

#[derive(Deserialize, Clone)]
pub(super) struct CatalogEntry {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) description: String,
    pub(super) definition: Definition,
    pub(super) revision: u64,
}

#[derive(Deserialize, Clone)]
pub(super) struct Upload {
    pub(super) name: String,
    #[serde(deserialize_with = "binary")]
    pub(super) content: Vec<u8>,
}

#[derive(Deserialize, Clone)]
pub(super) struct IssueEvent {
    #[serde(default)]
    pub(super) status_change: Option<StatusChange>,
    #[serde(default)]
    pub(super) work: Option<Box<LinkedWork>>,
    #[serde(default)]
    pub(super) approval: Option<Box<SuggestionEvent>>,
    #[serde(default)]
    pub(super) duplicate_change: Option<DuplicateChange>,
    #[serde(default)]
    pub(super) uploads: Vec<Upload>,
    pub(super) issue: Issue,
    pub(super) actor: String,
    pub(super) kind: Kind,
    pub(super) receipt: Option<Receipt>,
}

#[derive(Deserialize, Clone)]
pub(super) struct Receipt {
    pub(super) key: String,
    pub(super) fingerprint: [u8; 32],
}

#[derive(Deserialize, Clone)]
pub(super) struct DuplicateChange {
    pub(super) previous: Option<String>,
    pub(super) current: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Created,
    Updated,
    Closed,
    Reopened,
    StatusChanged,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum WorkKind {
    Execution,
    Review,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum WorkState {
    Active,
    Completed,
    Accepted,
    Closed,
    Failed,
    Canceled,
    Superseded,
}

#[derive(Deserialize, Clone)]
pub(super) struct LinkedWork {
    pub(super) issue_id: String,
    pub(super) task_id: String,
    pub(super) kind: WorkKind,
    pub(super) closes_issue: bool,
    pub(super) assignee: Principal,
    pub(super) assignee_actor: String,
    pub(super) state: WorkState,
    pub(super) requested_by: String,
    pub(super) issue_revision: u64,
    pub(super) completed_epoch: Option<u64>,
}

#[derive(Deserialize, Clone)]
pub(super) struct Suggestion {
    pub(super) id: String,
    pub(super) issue_id: String,
    pub(super) actor_id: String,
    pub(super) proposal: Proposal,
    pub(super) created_at_ms: u64,
    pub(super) state: State,
    pub(super) resolved_by: Option<String>,
    pub(super) resolved_at_ms: Option<u64>,
    pub(super) issue_event_revision: Option<u64>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Pending,
    Approved,
    Applied,
    Dismissed,
    Replaced,
    Invalidated,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "UPPERCASE")]
pub(super) enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Deserialize, Clone)]
pub(super) struct SuggestionEvent {
    pub(super) suggestion: Suggestion,
    pub(super) receipt: Option<Receipt>,
}

#[derive(Deserialize, Clone)]
pub(super) struct TransferredSuggestion {
    pub(super) item: Suggestion,
    pub(super) retry: Option<(String, Receipt)>,
}

#[derive(Deserialize, Clone)]
pub(super) struct Proposal {
    pub(super) action: Action,
    pub(super) confidence: Option<Confidence>,
    pub(super) rationale: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub(super) enum Action {
    SetType(String),
    AddLabel(String),
    AddField { name: String, value: FieldValue },
    AddAssignee(String),
    CloseIssue(CloseReason),
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "snake_case")]
pub(super) enum CloseReason {
    Completed,
    NotPlanned,
    Duplicate(String),
}

#[derive(Deserialize, Clone)]
pub(super) enum TransferEvent {
    Suggestion(Box<TransferredSuggestion>),
    Departed(Transfer),
    Arrived { transfer: Transfer, issue: Box<Issue> },
}

#[derive(Deserialize, Clone)]
pub(super) struct TransferReceipt {
    pub(super) source: IssueLocation,
    pub(super) destination: IssueLocation,
    pub(super) revision: u64,
}

#[derive(Deserialize, Clone)]
pub(super) struct Transfer {
    pub(super) receipt: TransferReceipt,
    pub(super) home: String,
    pub(super) home_number: u64,
    pub(super) channel: String,
    pub(super) actor: String,
    pub(super) key: String,
    pub(super) expected: Option<u64>,
}

#[derive(Deserialize, Clone)]
pub(super) struct IssueLocation {
    pub(super) board: String,
    pub(super) id: String,
    pub(super) number: u64,
}

#[derive(Deserialize, Clone)]
pub(super) struct CatalogEvent {
    #[serde(default)]
    pub(super) actor: Option<String>,
    pub(super) id: String,
    pub(super) revision: u64,
    pub(super) entry: Option<CatalogEntry>,
    pub(super) at_ms: u64,
}

#[derive(Deserialize, Clone)]
pub(super) struct DeletedIssue {
    pub(super) id: String,
    pub(super) number: u64,
    pub(super) revision: u64,
    pub(super) channel: String,
    pub(super) actor: String,
    pub(super) principal: Principal,
    pub(super) deleted_at_ms: u64,
}
