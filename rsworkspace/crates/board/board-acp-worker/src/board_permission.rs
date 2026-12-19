use std::sync::Mutex;
use std::time::Duration;

use board_client::BoardClient;
use board_client::trogonai::board::v1 as api;
use tokio_util::sync::CancellationToken;

use crate::{PermissionChoice, PermissionError, PermissionIdentity, PermissionResponder};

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

    async fn clear(&self, identity: &PermissionIdentity) {
        let Ok(task_id) = self.task_id() else { return };
        let _ = self
            .board
            .change_task(api::ChangeTaskRequest {
                board_id: self.board_id.clone(),
                thread_id: task_id,
                idempotency_key: Some(format!("permission-clear-{}-{}", identity.epoch, identity.tool_call)),
                action: Some(api::change_task_request::Action::ClearPermission(Box::new(
                    api::ClearPermission {
                        epoch: identity.epoch,
                        session: identity.session.clone(),
                        tool_call: identity.tool_call.clone(),
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            })
            .await;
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
        options: Vec<String>,
    ) -> Result<PermissionChoice, PermissionError> {
        let task_id = self.task_id()?;
        let request = api::ChangeTaskRequest {
            board_id: self.board_id.clone(),
            thread_id: task_id.clone(),
            idempotency_key: Some(format!("permission-request-{}-{}", identity.epoch, identity.tool_call)),
            action: Some(api::change_task_request::Action::RequestPermission(Box::new(
                api::RequestPermission {
                    epoch: identity.epoch,
                    session: identity.session.clone(),
                    tool_call: identity.tool_call.clone(),
                    options: options
                        .iter()
                        .map(|option_id| api::TaskPermissionOption {
                            option_id: option_id.clone(),
                            label: option_id.clone(),
                            kind: String::new(),
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        self.board
            .change_task(request)
            .await
            .map_err(|_| PermissionError::Stale)?;

        let cancelled = self
            .cancelled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let result = tokio::time::timeout(self.timeout, async {
            loop {
                let thread = self
                    .board
                    .get_thread(api::GetThreadRequest {
                        board_id: self.board_id.clone(),
                        thread_id: task_id.clone(),
                        ..Default::default()
                    })
                    .await
                    .map_err(|_| PermissionError::Stale)?
                    .into_owned();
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
                        if !choice.cancelled && !options.iter().any(|option| option == &choice.option_id) {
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
        self.clear(&identity).await;
        result
    }

    fn cancel(&self) {
        let mut cancelled = self.cancelled.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        cancelled.cancel();
        *cancelled = CancellationToken::new();
    }
}
