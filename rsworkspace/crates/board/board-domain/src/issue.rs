use crate::board::{ChannelPath, Principal};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueStatus {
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

impl IssueStatus {
    pub fn on_assignment(&mut self, has_workload: bool) {
        match (&*self, has_workload) {
            (Self::Backlog | Self::Todo, true) => *self = Self::InProgress,
            (Self::Backlog, false) => *self = Self::Todo,
            _ => {}
        }
    }
    pub fn category(&self) -> &'static str {
        match self {
            Self::Backlog => "backlog",
            Self::Todo => "planned",
            Self::InProgress | Self::InReview => "started",
            Self::Done => "completed",
            Self::NotPlanned => "not_planned",
            Self::Duplicate { .. } => "duplicate",
        }
    }

    pub fn state_reason(&self) -> Option<&'static str> {
        match self {
            Self::Done | Self::NotPlanned | Self::Duplicate { .. } => Some(self.category()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldValue {
    Text(String),
    Number(f64),
    Date(String),
    SingleSelect(String),
    MultiSelect(BTreeSet<String>),
}
impl FieldValue {
    pub fn matches_filter(&self, filter: &Self) -> bool {
        match (self, filter) {
            (Self::MultiSelect(actual), Self::MultiSelect(wanted)) => wanted.is_subset(actual),
            _ => self == filter,
        }
    }
    pub fn contains_option(&self, id: &str) -> bool {
        match self {
            Self::SingleSelect(value) => value == id,
            Self::MultiSelect(values) => values.contains(id),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewIssue {
    #[serde(default, skip_serializing_if = "crate::tenant_definitions::Assignments::empty")]
    pub tenant: crate::tenant_definitions::Assignments,
    pub channel: ChannelPath,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub status: IssueStatus,
    #[serde(default)]
    pub assignees: BTreeSet<String>,
    #[serde(default)]
    pub labels: BTreeSet<String>,
    pub issue_type: Option<String>,
    pub milestone: Option<String>,
    #[serde(default)]
    pub fields: BTreeMap<String, FieldValue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub number: u32,
    pub name: String,
    pub size: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub silent_mentions: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_origin: Option<String>,
    pub id: String,
    pub number: u64,
    pub revision: u64,
    #[serde(default)]
    pub pinned: bool,
    pub author: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub reopened_at_ms: Option<u64>,
    #[serde(flatten)]
    pub data: NewIssue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueChange {
    TenantType(Option<String>),
    TenantField {
        id: String,
        value: Option<FieldValue>,
    },
    Pinned(bool),
    Title(String),
    Body(String),
    Status(IssueStatus),
    Assignees(BTreeSet<String>),
    VerifiedAssignees {
        ids: BTreeSet<String>,
        workloads: BTreeSet<String>,
    },
    Assign {
        principal: Principal,
        enqueue: bool,
    },
    Labels(BTreeSet<String>),
    IssueType(Option<String>),
    Milestone(Option<String>),
    Field {
        name: String,
        value: Option<FieldValue>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum IssueError {
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("issue not found")]
    Missing,
    #[error("issue revision changed")]
    RevisionConflict,
    #[error("idempotency key belongs to a different issue request")]
    KeyConflict,
    #[error("duplicate references form a cycle")]
    DuplicateCycle,
}

impl NewIssue {
    pub fn validate(&self) -> Result<(), IssueError> {
        if self.issue_type.is_some() && self.tenant.issue_type.is_some() {
            return Err(IssueError::Invalid(
                "issue has both a board-local and tenant issue type",
            ));
        }
        if self.title.trim().is_empty() || self.title.len() > 1024 {
            return Err(IssueError::Invalid("issue title"));
        }
        if self.body.len() > 256 * 1024 {
            return Err(IssueError::Invalid("issue body"));
        }
        let names = self
            .assignees
            .iter()
            .chain(&self.labels)
            .chain(self.issue_type.iter())
            .chain(self.milestone.iter())
            .chain(self.fields.keys());
        if names.into_iter().any(|v| v.trim().is_empty() || v.len() > 256) {
            return Err(IssueError::Invalid("metadata name"));
        }
        for value in self.fields.values() {
            match value {
                FieldValue::Number(number) if !number.is_finite() => {
                    return Err(IssueError::Invalid("numeric field"));
                }
                FieldValue::Date(date) if !crate::issue_catalog::valid_date(date) => {
                    return Err(IssueError::Invalid("date field"));
                }
                FieldValue::SingleSelect(option) if option.trim().is_empty() => {
                    return Err(IssueError::Invalid("selection"));
                }
                FieldValue::MultiSelect(values)
                    if values.is_empty()
                        || values.len() > 100
                        || values.iter().any(|s| s.trim().is_empty() || s.len() > 256) =>
                {
                    return Err(IssueError::Invalid("multi-select membership"));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Issue {
    pub fn state_reason(&self) -> Option<&'static str> {
        self.data
            .status
            .state_reason()
            .or(self.reopened_at_ms.map(|_| "reopened"))
    }
    pub fn is_open(&self) -> bool {
        self.data.status.state_reason().is_none()
    }

    pub fn apply(&self, changes: &[IssueChange], now: u64) -> Result<Self, IssueError> {
        if changes.is_empty() {
            return Err(IssueError::Invalid("empty issue change"));
        }
        let mut updated = self.clone();
        let mut fields = BTreeSet::new();
        let mut workload_added = false;
        for change in changes {
            let property = match change {
                IssueChange::Pinned(pinned) => {
                    updated.pinned = *pinned;
                    "pinned"
                }
                IssueChange::Title(v) => {
                    updated.data.title.clone_from(v);
                    "title"
                }
                IssueChange::Body(v) => {
                    updated.data.body.clone_from(v);
                    "body"
                }
                IssueChange::Status(v) => {
                    updated.data.status.clone_from(v);
                    "status"
                }
                IssueChange::Assignees(v) => {
                    updated.data.assignees.clone_from(v);
                    "assignees"
                }
                IssueChange::VerifiedAssignees { ids, workloads } => {
                    workload_added = workloads.difference(&self.data.assignees).next().is_some();
                    updated.data.assignees.clone_from(ids);
                    "assignees"
                }
                IssueChange::Assign { principal, .. } => {
                    let id: String = match principal {
                        Principal::Person(id) | Principal::Workload(id) => id.clone().into(),
                    };
                    workload_added = matches!(principal, Principal::Workload(_)) && !self.data.assignees.contains(&id);
                    updated.data.assignees.insert(id);
                    "assignees"
                }
                IssueChange::Labels(v) => {
                    updated.data.labels.clone_from(v);
                    "labels"
                }
                IssueChange::IssueType(v) => {
                    if v.is_some() {
                        updated.data.tenant.issue_type = None;
                    }
                    updated.data.issue_type.clone_from(v);
                    "issue_type"
                }
                IssueChange::TenantType(v) => {
                    if v.is_some() {
                        updated.data.issue_type = None;
                    }
                    updated.data.tenant.issue_type.clone_from(v);
                    "issue_type"
                }
                IssueChange::TenantField { id, value } => {
                    if !fields.insert(format!("tenant_field:{id}")) {
                        return Err(IssueError::Invalid("repeated tenant field"));
                    }
                    match value {
                        Some(v) => {
                            updated.data.tenant.fields.insert(id.clone(), v.clone());
                        }
                        None => {
                            updated.data.tenant.fields.remove(id);
                        }
                    }
                    continue;
                }
                IssueChange::Milestone(v) => {
                    updated.data.milestone.clone_from(v);
                    "milestone"
                }
                IssueChange::Field { name, value } => {
                    if name.trim().is_empty() || !fields.insert(format!("field:{name}")) {
                        return Err(IssueError::Invalid("field name or repeated change"));
                    }
                    match value {
                        Some(v) => {
                            updated.data.fields.insert(name.clone(), v.clone());
                        }
                        None => {
                            updated.data.fields.remove(name);
                        }
                    }
                    continue;
                }
            };
            if !fields.insert(property.to_owned()) {
                return Err(IssueError::Invalid("repeated issue change"));
            }
        }
        if !fields.contains("status") && !updated.data.assignees.is_subset(&self.data.assignees) {
            updated.data.status.on_assignment(workload_added);
        }
        updated.data.validate()?;
        if !updated.silent_mentions.is_empty() && (fields.contains("body") || fields.contains("title")) {
            let mut present = crate::thread::mentioned_handles(&updated.data.body);
            present.extend(crate::thread::mentioned_handles(&updated.data.title));
            updated.silent_mentions.retain(|handle| present.contains(handle));
        }
        updated.revision = self
            .revision
            .checked_add(1)
            .ok_or(IssueError::Invalid("revision overflow"))?;
        updated.updated_at_ms = now.max(self.updated_at_ms);
        if !self.is_open() && updated.is_open() {
            updated.reopened_at_ms = Some(updated.updated_at_ms);
        }
        Ok(updated)
    }
}

#[cfg(test)]
mod assignment_tests {
    use super::IssueStatus;
    #[test]
    fn person_and_workload_assignment_preserve_review_and_closed_status() {
        for (source, human, worker) in [
            (IssueStatus::Backlog, IssueStatus::Todo, IssueStatus::InProgress),
            (IssueStatus::Todo, IssueStatus::Todo, IssueStatus::InProgress),
            (
                IssueStatus::InProgress,
                IssueStatus::InProgress,
                IssueStatus::InProgress,
            ),
            (IssueStatus::InReview, IssueStatus::InReview, IssueStatus::InReview),
            (IssueStatus::Done, IssueStatus::Done, IssueStatus::Done),
            (
                IssueStatus::NotPlanned,
                IssueStatus::NotPlanned,
                IssueStatus::NotPlanned,
            ),
        ] {
            let mut as_human = source.clone();
            let mut as_worker = source;
            as_human.on_assignment(false);
            as_worker.on_assignment(true);
            assert_eq!(as_human, human);
            assert_eq!(as_worker, worker);
        }
    }
}
