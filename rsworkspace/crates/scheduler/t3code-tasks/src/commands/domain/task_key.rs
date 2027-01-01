use trogonai_t3code_tasks_proto::v1alpha1;
use uuid::Uuid;

use super::TaskId;
use crate::constants::{MAX_TASK_KEY_BYTES, TASK_ID_NAMESPACE};

/// Why a task key was refused. Never echoes the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TaskKeyError {
    #[error("task_key cannot be empty")]
    Empty,
    #[error("task_key is longer than {MAX_TASK_KEY_BYTES} bytes")]
    TooLong,
    #[error("task_key cannot contain control characters")]
    ContainsControlCharacter,
}

/// T3 Code's own name for a task, unique within its owner. The task id is a one-way
/// hash of it, so both are recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskKey(String);

impl TaskKey {
    /// The rule new ids are derived by.
    const IDENTITY_VERSION: v1alpha1::TaskIdentityVersion = v1alpha1::TaskIdentityVersion::TASK_IDENTITY_VERSION_V1;

    pub fn parse(raw: &str) -> Result<Self, TaskKeyError> {
        if raw.is_empty() {
            return Err(TaskKeyError::Empty);
        }
        if raw.len() > MAX_TASK_KEY_BYTES {
            return Err(TaskKeyError::TooLong);
        }
        if raw.chars().any(char::is_control) {
            return Err(TaskKeyError::ContainsControlCharacter);
        }
        Ok(Self(raw.to_owned()))
    }

    pub fn task_id(&self) -> TaskId {
        TaskId::from(Uuid::new_v5(&TASK_ID_NAMESPACE, self.0.as_bytes()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn identity(&self) -> v1alpha1::TaskIdentity {
        v1alpha1::TaskIdentity {
            id: self.task_id().to_string(),
            key: self.0.clone(),
            version: Self::IDENTITY_VERSION.into(),
        }
    }
}
