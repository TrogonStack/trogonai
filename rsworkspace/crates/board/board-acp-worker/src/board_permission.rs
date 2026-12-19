use std::sync::Mutex;
use std::time::Duration;

use board_client::BoardClient;
use board_client::trogonai::board::v1 as api;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::{PermissionChoice, PermissionError, PermissionIdentity, PermissionOption, PermissionResponder};

/// Board-backed permission responder. The pending request is durable in the
/// task projection, while the worker waits for the reviewer to answer it.
pub struct BoardPermissionResponder {
    board: BoardClient,
    board_id: String,
    task_id: Mutex<Option<String>>,
    timeout: Duration,
    cancelled: Mutex<CancellationToken>,
}

impl BoardPermissionResponder {
    pub fn new(board: BoardClient, board_id: impl Into<String>, timeout: Duration) -> Self {
        Self {
            board,
            board_id: board_id.into(),
            task_id: Mutex::new(None),
            timeout,
            cancelled: Mutex::new(CancellationToken::new()),
        }
    }

    pub fn bind_task(&self, task_id: impl Into<String>) {
        *self.task_id.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(task_id.into());
    }

    fn task_id(&self) -> Result<String, PermissionError> {
        self.task_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or(PermissionError::Stale)
    }

    fn idempotency_key(prefix: &str, identity: &PermissionIdentity) -> String {
        let mut digest = Sha256::new();
        digest.update(identity.epoch.to_be_bytes());
        digest.update((identity.session.len() as u64).to_be_bytes());
        digest.update(identity.session.as_bytes());
        digest.update((identity.tool_call.len() as u64).to_be_bytes());
        digest.update(identity.tool_call.as_bytes());
        format!("{prefix}-{}", hex::encode(digest.finalize()))
    }

    async fn clear(&self, task_id: &str, identity: &PermissionIdentity) -> bool {
        let result = tokio::time::timeout(
            self.timeout,
            self.board.change_task(api::ChangeTaskRequest {
                board_id: self.board_id.clone(),
                thread_id: task_id.to_owned(),
                idempotency_key: Some(Self::idempotency_key("permission-clear", identity)),
                action: Some(api::change_task_request::Action::ClearPermission(Box::new(
                    api::ClearPermission {
                        epoch: identity.epoch,
                        session: identity.session.clone(),
                        tool_call: identity.tool_call.clone(),
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            }),
        )
        .await;
        match result {
            Ok(Ok(_)) => true,
            Ok(Err(error)) => {
                tracing::warn!(%error, "Could not clear Board permission request");
                false
            }
            Err(_) => {
                tracing::warn!("Timed out clearing Board permission request");
                false
            }
        }
    }

    async fn cancel_request(&self, task_id: &str, identity: &PermissionIdentity) -> bool {
        let result = tokio::time::timeout(
            self.timeout,
            self.board.change_task(api::ChangeTaskRequest {
                board_id: self.board_id.clone(),
                thread_id: task_id.to_owned(),
                idempotency_key: Some(Self::idempotency_key("permission-cancel", identity)),
                action: Some(api::change_task_request::Action::AnswerPermission(Box::new(
                    api::AnswerPermission {
                        epoch: identity.epoch,
                        session: identity.session.clone(),
                        tool_call: identity.tool_call.clone(),
                        option_id: String::new(),
                        cancelled: true,
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            }),
        )
        .await;
        match result {
            Ok(Ok(_)) => true,
            Ok(Err(error)) => {
                tracing::warn!(%error, "Could not cancel Board permission request");
                false
            }
            Err(_) => {
                tracing::warn!("Timed out cancelling Board permission request");
                false
            }
        }
    }
}

#[async_trait::async_trait]
impl PermissionResponder for BoardPermissionResponder {
    fn bind_task(&self, task_id: &str) {
        BoardPermissionResponder::bind_task(self, task_id.to_owned());
    }

    async fn request(
        &self,
        identity: PermissionIdentity,
        options: Vec<PermissionOption>,
    ) -> Result<PermissionChoice, PermissionError> {
        let task_id = self.task_id()?;
        let cancelled = self
            .cancelled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let request = api::ChangeTaskRequest {
            board_id: self.board_id.clone(),
            thread_id: task_id.clone(),
            idempotency_key: Some(Self::idempotency_key("permission-request", &identity)),
            action: Some(api::change_task_request::Action::RequestPermission(Box::new(
                api::RequestPermission {
                    epoch: identity.epoch,
                    session: identity.session.clone(),
                    tool_call: identity.tool_call.clone(),
                    options: options
                        .iter()
                        .map(|option| api::TaskPermissionOption {
                            option_id: option.option_id.to_string(),
                            label: option.name.clone(),
                            kind: match option.kind {
                                agent_client_protocol::v1::schema::PermissionOptionKind::AllowOnce => "allow_once",
                                agent_client_protocol::v1::schema::PermissionOptionKind::AllowAlways => "allow_always",
                                agent_client_protocol::v1::schema::PermissionOptionKind::RejectOnce => "reject_once",
                                agent_client_protocol::v1::schema::PermissionOptionKind::RejectAlways => {
                                    "reject_always"
                                }
                                _ => "",
                            }
                            .into(),
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        match tokio::time::timeout(self.timeout, self.board.change_task(request)).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, "Could not submit Board permission request");
                self.cancel_request(&task_id, &identity).await;
                self.clear(&task_id, &identity).await;
                return Err(PermissionError::Stale);
            }
            Err(_) => {
                tracing::warn!("Timed out submitting Board permission request");
                self.cancel_request(&task_id, &identity).await;
                self.clear(&task_id, &identity).await;
                return Err(PermissionError::Stale);
            }
        }
        let result = tokio::time::timeout(self.timeout, async {
            loop {
                let thread = match self
                    .board
                    .get_thread(api::GetThreadRequest {
                        board_id: self.board_id.clone(),
                        thread_id: task_id.clone(),
                        ..Default::default()
                    })
                    .await
                {
                    Ok(thread) => thread.into_owned(),
                    Err(_) => {
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_millis(200)) => {}
                            () = cancelled.cancelled() => return Err(PermissionError::Cancelled),
                        }
                        continue;
                    }
                };
                if let Some(permission) = thread.task.as_option().and_then(|task| task.permission.as_option()) {
                    if permission.epoch != identity.epoch
                        || permission.session != identity.session
                        || permission.tool_call != identity.tool_call
                    {
                        return Err(PermissionError::Stale);
                    }
                    if permission.response_cancelled || !permission.response_option_id.is_empty() {
                        let choice = PermissionChoice {
                            option_id: permission.response_option_id.clone(),
                            cancelled: permission.response_cancelled,
                        };
                        if !choice.cancelled
                            && !options
                                .iter()
                                .any(|option| option.option_id.to_string() == choice.option_id)
                        {
                            return Err(PermissionError::InvalidOption);
                        }
                        return Ok(choice);
                    }
                }
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(200)) => {}
                    () = cancelled.cancelled() => return Err(PermissionError::Cancelled),
                }
            }
        })
        .await
        .unwrap_or(Err(PermissionError::TimedOut));
        if matches!(result, Err(PermissionError::TimedOut | PermissionError::Cancelled)) {
            // Persist cancellation before clearing the request so a late
            // reviewer answer cannot settle an abandoned callback.
            if !self.cancel_request(&task_id, &identity).await {
                tracing::warn!("Cancellation was not persisted before clearing Board permission request");
            }
        }
        self.clear(&task_id, &identity).await;
        result
    }

    fn cancel(&self) {
        let mut cancelled = self.cancelled.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        cancelled.cancel();
        *cancelled = CancellationToken::new();
    }
}
