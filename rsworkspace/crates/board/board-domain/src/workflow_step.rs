use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowBaseStatus {
    Backlog = 1,
    Todo = 2,
    InProgress = 3,
    InReview = 4,
    Done = 5,
    NotPlanned = 6,
    Duplicate = 7,
}

impl WorkflowBaseStatus {
    pub const ALL: [Self; 7] = [
        Self::Backlog,
        Self::Todo,
        Self::InProgress,
        Self::InReview,
        Self::Done,
        Self::NotPlanned,
        Self::Duplicate,
    ];

    pub const fn id(self) -> u32 {
        self as u32
    }

    pub const fn from_id(id: u32) -> Option<Self> {
        match id {
            1 => Some(Self::Backlog),
            2 => Some(Self::Todo),
            3 => Some(Self::InProgress),
            4 => Some(Self::InReview),
            5 => Some(Self::Done),
            6 => Some(Self::NotPlanned),
            7 => Some(Self::Duplicate),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Backlog => "Backlog",
            Self::Todo => "Todo",
            Self::InProgress => "In progress",
            Self::InReview => "In review",
            Self::Done => "Done",
            Self::NotPlanned => "Not planned",
            Self::Duplicate => "Duplicate",
        }
    }

    pub const fn category(self) -> &'static str {
        match self {
            Self::Backlog => "backlog",
            Self::Todo => "planned",
            Self::InProgress | Self::InReview => "started",
            Self::Done => "completed",
            Self::NotPlanned => "not_planned",
            Self::Duplicate => "duplicate",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct WorkflowStepId(String);

impl WorkflowStepId {
    pub fn parse(value: impl Into<String>) -> Result<Self, WorkflowStepIdError> {
        let value = value.into();
        let suffix = value.strip_prefix("wfs_").ok_or(WorkflowStepIdError)?;
        if suffix.is_empty()
            || value.len() > 128
            || !suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(WorkflowStepIdError);
        }
        Ok(Self(value))
    }

    pub fn builtin(base: WorkflowBaseStatus) -> Self {
        let slug = match base {
            WorkflowBaseStatus::Backlog => "backlog",
            WorkflowBaseStatus::Todo => "todo",
            WorkflowBaseStatus::InProgress => "in-progress",
            WorkflowBaseStatus::InReview => "in-review",
            WorkflowBaseStatus::Done => "done",
            WorkflowBaseStatus::NotPlanned => "not-planned",
            WorkflowBaseStatus::Duplicate => "duplicate",
        };
        Self(format!("wfs_{slug}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for WorkflowStepId {
    type Error = WorkflowStepIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl fmt::Display for WorkflowStepId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid workflow step id")]
pub struct WorkflowStepIdError;
