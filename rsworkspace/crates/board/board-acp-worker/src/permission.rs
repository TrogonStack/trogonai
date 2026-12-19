use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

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
        options: Vec<String>,
    ) -> Result<PermissionChoice, PermissionError>;
    fn bind_task(&self, _task_id: &str) {}
    fn cancel(&self);
}

struct Pending {
    identity: PermissionIdentity,
    options: Vec<String>,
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
        if !choice.cancelled && !pending.options.iter().any(|id| id == &choice.option_id) {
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
        options: Vec<String>,
    ) -> Result<PermissionChoice, PermissionError> {
        let (sender, receiver) = oneshot::channel();
        let cancelled = self.cancelled.lock().unwrap_or_else(PoisonError::into_inner).clone();
        {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if pending.is_some() {
                return Err(PermissionError::Replaced);
            }
            *pending = Some(Pending {
                identity,
                options,
                answer: sender,
            });
        }
        let result = tokio::select! {
            result = receiver => result.unwrap_or(Err(PermissionError::Stale)),
            () = tokio::time::sleep(self.timeout) => Err(PermissionError::TimedOut),
            () = cancelled.cancelled() => Err(PermissionError::Cancelled),
        };
        self.pending.lock().unwrap_or_else(PoisonError::into_inner).take();
        result
    }
}

#[async_trait::async_trait]
impl PermissionResponder for PermissionBroker {
    async fn request(
        &self,
        identity: PermissionIdentity,
        options: Vec<String>,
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
mod tests {
    use super::*;

    fn identity(epoch: u64, session: &str, tool_call: &str) -> PermissionIdentity {
        PermissionIdentity {
            epoch,
            session: session.to_owned(),
            tool_call: tool_call.to_owned(),
        }
    }

    #[tokio::test]
    async fn exact_identity_and_one_shot_settlement() {
        let broker = std::sync::Arc::new(PermissionBroker::new(Duration::from_secs(1)));
        let request = identity(4, "session", "call");
        let wait_broker = broker.clone();
        let wait_identity = request.clone();
        let wait = tokio::spawn(async move {
            wait_broker
                .request(wait_identity, vec!["allow".into(), "deny".into()])
                .await
        });
        tokio::task::yield_now().await;
        assert_eq!(
            broker.respond(
                &identity(3, "session", "call"),
                PermissionChoice {
                    option_id: "allow".into(),
                    cancelled: false
                }
            ),
            Err(PermissionError::Stale)
        );
        broker
            .respond(
                &request,
                PermissionChoice {
                    option_id: "allow".into(),
                    cancelled: false,
                },
            )
            .unwrap();
        assert_eq!(wait.await.unwrap().unwrap().option_id, "allow");
        assert_eq!(
            broker.respond(
                &request,
                PermissionChoice {
                    option_id: "deny".into(),
                    cancelled: false
                }
            ),
            Err(PermissionError::Stale)
        );
    }

    #[tokio::test]
    async fn invalid_options_and_replacement_are_rejected() {
        let broker = std::sync::Arc::new(PermissionBroker::new(Duration::from_secs(1)));
        let first = identity(1, "s", "a");
        let wait_broker = broker.clone();
        let wait_identity = first.clone();
        let wait = tokio::spawn(async move { wait_broker.request(wait_identity, vec!["allow".into()]).await });
        tokio::task::yield_now().await;
        assert_eq!(
            broker.request(identity(1, "s", "b"), vec!["deny".into()]).await,
            Err(PermissionError::Replaced)
        );
        assert_eq!(
            broker.respond(
                &first,
                PermissionChoice {
                    option_id: "other".into(),
                    cancelled: false
                }
            ),
            Err(PermissionError::InvalidOption)
        );
        broker
            .respond(
                &first,
                PermissionChoice {
                    option_id: String::new(),
                    cancelled: true,
                },
            )
            .unwrap();
        assert!(wait.await.unwrap().unwrap().cancelled);
    }

    #[tokio::test]
    async fn timeout_and_cancellation_settle_without_a_response() {
        let broker = PermissionBroker::new(Duration::from_millis(1));
        assert_eq!(
            broker.request(identity(1, "s", "a"), vec!["allow".into()]).await,
            Err(PermissionError::TimedOut)
        );

        let broker = std::sync::Arc::new(PermissionBroker::new(Duration::from_secs(1)));
        let cancel_broker = broker.clone();
        let cancel =
            tokio::spawn(async move { cancel_broker.request(identity(1, "s", "a"), vec!["allow".into()]).await });
        tokio::task::yield_now().await;
        broker.cancel();
        assert_eq!(cancel.await.unwrap(), Err(PermissionError::Cancelled));

        let identity = identity(2, "s", "b");
        let next_broker = broker.clone();
        let next_identity = identity.clone();
        let next = tokio::spawn(async move { next_broker.request(next_identity, vec!["allow".into()]).await });
        tokio::task::yield_now().await;
        broker
            .respond(
                &identity,
                PermissionChoice {
                    option_id: "allow".into(),
                    cancelled: false,
                },
            )
            .unwrap();
        assert_eq!(next.await.unwrap().unwrap().option_id, "allow");
    }
}
