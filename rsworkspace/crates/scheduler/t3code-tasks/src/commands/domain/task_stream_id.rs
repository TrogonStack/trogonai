use std::fmt;

use sha2::{Digest, Sha256};
use trogon_decider_runtime::CommandPrincipal;
use trogon_identity_types::{SubjectPrincipal, SubjectPrincipalError};
use trogon_scheduler::ScheduleOwner;
use trogon_scheduler::commands::domain::ScheduleId;
use uuid::Uuid;

use super::TaskId;
use crate::constants::{DUE_SUBJECT_ROOT, EVENTS_SUBJECT_ROOT, SCHEDULER_PREFIX};

#[derive(Debug, thiserror::Error)]
pub enum TaskStreamIdError {
    #[error("subject does not name a task")]
    Subject,
    #[error(transparent)]
    Principal(#[from] SubjectPrincipalError),
    #[error("event names another task than its subject")]
    Mismatch,
}

/// Names one task stream: the owner and the owner's task id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskStreamId {
    owner: CommandPrincipal,
    task: TaskId,
    /// `{kind}.{id}.{task-token}`, the tail of every subject about this task.
    tail: String,
}

impl TaskStreamId {
    pub fn new(owner: CommandPrincipal, task: TaskId) -> Self {
        let token = task.storage_key();
        let tail = format!("{}.{}.{token}", owner.kind(), owner.id());
        Self { owner, task, tail }
    }

    /// Reads the key of a recorded event from its subject and the task id it carries.
    pub fn from_event(subject: &str, task: TaskId) -> Result<Self, TaskStreamIdError> {
        let mut tokens = subject
            .strip_prefix(EVENTS_SUBJECT_ROOT)
            .and_then(|tail| tail.strip_prefix('.'))
            .ok_or(TaskStreamIdError::Subject)?
            .split('.');
        let (Some(kind), Some(id), Some(_), None) = (tokens.next(), tokens.next(), tokens.next(), tokens.next()) else {
            return Err(TaskStreamIdError::Subject);
        };
        let principal = SubjectPrincipal::from_tokens(kind, id)?;
        let key = Self::new(CommandPrincipal::new(principal.kind(), principal.principal_id()), task);
        if key.event_subject() != subject {
            return Err(TaskStreamIdError::Mismatch);
        }
        Ok(key)
    }

    pub fn owner(&self) -> &CommandPrincipal {
        &self.owner
    }

    pub fn task_id(&self) -> &TaskId {
        &self.task
    }

    pub fn event_subject(&self) -> String {
        format!("{EVENTS_SUBJECT_ROOT}.{}", self.tail)
    }

    /// The subject the task's timer publishes to when it fires.
    pub fn due_subject(&self) -> String {
        format!("{DUE_SUBJECT_ROOT}.{}", self.tail)
    }

    /// The scheduler command subject of the owner.
    pub fn scheduler_subject(&self) -> String {
        format!(
            "{SCHEDULER_PREFIX}.{}.{}.DeciderService.Decide",
            self.owner.kind(),
            self.owner.id()
        )
    }

    /// The read model key. The owner is hex encoded because a principal id may
    /// hold characters a bucket key cannot.
    pub fn row_key(&self) -> String {
        let token = self.tail.rsplit('.').next().unwrap_or_default();
        format!("{}{token}", owner_row_prefix(&self.owner))
    }

    /// The timer of one timing revision. A replaced timer never comes back under the same id.
    pub fn schedule_id(&self, timer_revision: u64) -> ScheduleId {
        let digest = Sha256::new()
            .chain_update(self.task.to_string())
            .chain_update([0])
            .chain_update(timer_revision.to_be_bytes())
            .finalize();
        let mut number = [0; 8];
        number.copy_from_slice(&digest[..8]);
        ScheduleOwner::from_principal(&self.owner).schedule_id(u64::from_be_bytes(number))
    }

    /// Namespaces command ids, which JetStream deduplicates across the whole stream.
    pub fn command_namespace(&self) -> Uuid {
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&Sha256::digest(&self.tail)[..16]);
        Uuid::from_bytes(bytes)
    }
}

pub(crate) fn owner_row_prefix(owner: &CommandPrincipal) -> String {
    format!("{}.", hex::encode(owner.to_string()))
}

impl fmt::Display for TaskStreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.tail)
    }
}

impl AsRef<str> for TaskStreamId {
    fn as_ref(&self) -> &str {
        &self.tail
    }
}
