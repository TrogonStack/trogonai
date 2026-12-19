use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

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
    fn bind_task(&self, _task_id: &str) {}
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
    cancelled: Mutex<CancellationToken>,
}

impl PermissionBroker {
    pub fn new(timeout: Duration) -> Self {
        Self {
            pending: Mutex::new(None),
            timeout,
            cancelled: Mutex::new(CancellationToken::new()),
        }
    }

    pub fn respond(&self, identity: &PermissionIdentity, choice: PermissionChoice) -> Result<(), PermissionError> {
        let mut pending_slot = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let pending = pending_slot.as_ref().ok_or(PermissionError::Stale)?;
        if pending.identity != *identity {
            return Err(PermissionError::Stale);
        }
        if !choice.cancelled
            && !pending
                .options
                .iter()
                .any(|option| option.option_id.to_string() == choice.option_id)
        {
            return Err(PermissionError::InvalidOption);
        }
        let pending = pending_slot.take().ok_or(PermissionError::Stale)?;
        pending.answer.send(Ok(choice)).map_err(|_| PermissionError::Stale)
    }

    pub fn cancel(&self) {
        let mut cancelled = self.cancelled.lock().unwrap_or_else(PoisonError::into_inner);
        cancelled.cancel();
        *cancelled = CancellationToken::new();
    }

    pub async fn request(
        &self,
        identity: PermissionIdentity,
        options: Vec<PermissionOption>,
    ) -> Result<PermissionChoice, PermissionError> {
        let (sender, receiver) = oneshot::channel();
        let cancelled = self.cancelled.lock().unwrap_or_else(PoisonError::into_inner).clone();
        {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if pending.is_some() {
                return Err(PermissionError::Replaced);
            }
            *pending = Some(Pending {
                identity: identity.clone(),
                options,
                answer: sender,
            });
        }
        let result = tokio::select! {
            result = receiver => result.unwrap_or(Err(PermissionError::Stale)),
            () = tokio::time::sleep(self.timeout) => Err(PermissionError::TimedOut),
            () = cancelled.cancelled() => Err(PermissionError::Cancelled),
        };
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if pending.as_ref().is_some_and(|current| current.identity == identity) {
            pending.take();
        }
        result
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
