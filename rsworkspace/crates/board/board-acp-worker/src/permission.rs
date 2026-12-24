use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;

pub use agent_client_protocol::v1::schema::PermissionOption;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PermissionIdentity {
    pub epoch: u64,
    pub session: String,
    pub tool_call: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionChoice {
    pub option_id: String,
    pub cancelled: bool,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PermissionError {
    #[error("a different permission request is already pending")]
    Replaced,
    #[error("permission response identity is stale")]
    Stale,
    #[error("permission option is not offered")]
    InvalidOption,
    #[error("permission request timed out")]
    TimedOut,
    #[error("permission request was cancelled")]
    Cancelled,
}

#[async_trait::async_trait]
pub trait PermissionResponder: Send + Sync {
    async fn request(
        &self,
        identity: PermissionIdentity,
        options: Vec<PermissionOption>,
    ) -> Result<PermissionChoice, PermissionError>;
    async fn request_with_context(
        &self,
        identity: PermissionIdentity,
        options: Vec<PermissionOption>,
        _operation: String,
    ) -> Result<PermissionChoice, PermissionError> {
        self.request(identity, options).await
    }
    fn bind_task(&self, _task_id: &str, _thread_id: &str) {}
    fn cancel(&self);
}

struct Pending {
    identity: PermissionIdentity,
    options: Vec<PermissionOption>,
    answer: oneshot::Sender<Result<PermissionChoice, PermissionError>>,
}

/// One-shot broker for supervised permission requests.
///
/// The identity includes the Board lease epoch, ACP session and ACP tool-call
/// identity. A response consumes the pending entry before waking the waiter,
/// so duplicate responses cannot settle the same call twice.
pub struct PermissionBroker {
    pending: Mutex<Option<Pending>>,
    timeout: Duration,
}

impl PermissionBroker {
    pub fn new(timeout: Duration) -> Self {
        Self {
            pending: Mutex::new(None),
            timeout,
        }
    }

    pub fn respond(&self, identity: &PermissionIdentity, choice: PermissionChoice) -> Result<(), PermissionError> {
        let mut pending_slot = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let pending = pending_slot.as_ref().ok_or(PermissionError::Stale)?;
        if pending.identity != *identity {
            return Err(PermissionError::Stale);
        }
        let valid = if choice.cancelled {
            choice.option_id.is_empty()
        } else {
            pending
                .options
                .iter()
                .any(|option| *option.option_id.0 == choice.option_id)
        };
        if !valid {
            return Err(PermissionError::InvalidOption);
        }
        let pending = pending_slot.take().ok_or(PermissionError::Stale)?;
        pending.answer.send(Ok(choice)).map_err(|_| PermissionError::Stale)
    }

    pub fn cancel(&self) {
        if let Some(pending) = self.pending.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = pending.answer.send(Err(PermissionError::Cancelled));
        }
    }

    pub async fn request(
        &self,
        identity: PermissionIdentity,
        options: Vec<PermissionOption>,
    ) -> Result<PermissionChoice, PermissionError> {
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if pending.as_ref().is_some_and(|request| !request.answer.is_closed()) {
                return Err(PermissionError::Replaced);
            }
            *pending = Some(Pending {
                identity,
                options,
                answer: sender,
            });
        }
        // Dropping the receiver releases this slot without touching a newer waiter.
        tokio::time::timeout(self.timeout, receiver)
            .await
            .map_err(|_| PermissionError::TimedOut)?
            .unwrap_or(Err(PermissionError::Stale))
    }
}

#[async_trait::async_trait]
impl PermissionResponder for PermissionBroker {
    async fn request(
        &self,
        identity: PermissionIdentity,
        options: Vec<PermissionOption>,
    ) -> Result<PermissionChoice, PermissionError> {
        PermissionBroker::request(self, identity, options).await
    }

    fn cancel(&self) {
        PermissionBroker::cancel(self);
    }
}

impl std::fmt::Debug for PermissionBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PermissionBroker")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
