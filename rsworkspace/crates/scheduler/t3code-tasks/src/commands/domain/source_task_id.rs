use trogonai_proto::t3code_tasks::v1alpha1;
use uuid::Uuid;

use super::TaskId;
use crate::constants::{MAX_SOURCE_TASK_ID_BYTES, TASK_ID_NAMESPACE};

/// Why a source task id was refused. Never echoes the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SourceTaskIdError {
    #[error("source_task_id cannot be empty")]
    Empty,
    #[error("source_task_id is longer than {MAX_SOURCE_TASK_ID_BYTES} bytes")]
    TooLong,
    #[error("source_task_id cannot contain control characters")]
    ContainsControlCharacter,
    #[error("task_id is not the UUIDv5 of source_task_id")]
    Mismatch,
}

/// T3 Code's own id for a task. The task id is a one-way hash of it, so it is
/// recorded beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceTaskId(String);

impl SourceTaskId {
    /// The rule `task_id` applies.
    pub const IDENTITY_VERSION: v1alpha1::TaskIdentityVersion = v1alpha1::TaskIdentityVersion::TASK_IDENTITY_VERSION_V1;

    pub fn parse(raw: &str) -> Result<Self, SourceTaskIdError> {
        if raw.is_empty() {
            return Err(SourceTaskIdError::Empty);
        }
        if raw.len() > MAX_SOURCE_TASK_ID_BYTES {
            return Err(SourceTaskIdError::TooLong);
        }
        if raw.chars().any(char::is_control) {
            return Err(SourceTaskIdError::ContainsControlCharacter);
        }
        Ok(Self(raw.to_owned()))
    }

    /// Reads an id that must be what `task` was derived from.
    pub fn parse_for(raw: &str, task: &TaskId) -> Result<Self, SourceTaskIdError> {
        let source = Self::parse(raw)?;
        if source.task_id() == *task {
            Ok(source)
        } else {
            Err(SourceTaskIdError::Mismatch)
        }
    }

    pub fn task_id(&self) -> TaskId {
        TaskId::from(Uuid::new_v5(&TASK_ID_NAMESPACE, self.0.as_bytes()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
