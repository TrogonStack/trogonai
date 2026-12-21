use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use agent_client_protocol::v1::schema::PermissionOptionKind;
use board_client::BoardClient;
use board_client::trogonai::board::v1alpha1::{self as api, change_task_request::Action};
use connectrpc::ErrorCode;
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_util::sync::CancellationToken;
use trogon_std::time::{EpochClock, SystemClock};

use crate::{PermissionChoice, PermissionError, PermissionIdentity, PermissionOption, PermissionResponder};

/// Board-backed permission responder. The pending request is durable in the
/// task projection, while the worker waits for the reviewer to answer it.
pub struct BoardPermissionResponder {
    board: BoardClient,
    board_id: String,
    timeout: Duration,
    binding: Mutex<Option<Binding>>,
}

#[derive(Clone)]
struct Binding {
    task_id: String,
    thread_id: String,
    cancelled: CancellationToken,
    callbacks: Arc<tokio::sync::Mutex<Callbacks>>,
}

#[derive(Default)]
struct Callbacks {
    seen: HashSet<PermissionIdentity>,
    // Install before submitting so dropping the callback cannot lose the cleanup obligation.
    pending: Option<Pending>,
}

struct Pending {
    request: api::RequestPermission,
    deadline: Instant,
    submission: Submission,
}

enum Submission {
    NoWrite,
    Uncertain,
    Accepted,
}

fn matches_request(request: &api::RequestPermission, permission: &api::TaskPermission) -> bool {
    permission.epoch == request.epoch
        && permission.request_id == request.request_id
        && permission.expires_at_ms == request.expires_at_ms
        && permission.session == request.session
        && permission.tool_call == request.tool_call
        && permission.options == request.options
        && permission.operation == request.operation
}

fn board_option(option: PermissionOption) -> api::TaskPermissionOption {
    api::TaskPermissionOption {
        option_id: option.option_id.to_string(),
        label: option.name,
        kind: match option.kind {
            PermissionOptionKind::AllowOnce => "allow_once",
            PermissionOptionKind::AllowAlways => "allow_always",
            PermissionOptionKind::RejectOnce => "reject_once",
            PermissionOptionKind::RejectAlways => "reject_always",
            _ => "",
        }
        .into(),
        ..Default::default()
    }
}

impl BoardPermissionResponder {
    pub fn new(board: BoardClient, board_id: impl Into<String>, timeout: Duration) -> Self {
        Self {
            board,
            board_id: board_id.into(),
            timeout,
            binding: Mutex::new(None),
        }
    }

    pub fn bind_task(&self, task_id: &str, thread_id: &str) {
        let mut binding = self.binding.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(previous) = binding.replace(Binding {
            task_id: task_id.into(),
            thread_id: thread_id.into(),
            cancelled: CancellationToken::new(),
            callbacks: Arc::default(),
        }) {
            previous.cancelled.cancel();
        }
    }

    fn idempotency_key(prefix: &str, identity: &api::RequestPermission) -> String {
        let mut digest = Sha256::new();
        digest.update(identity.epoch.to_be_bytes());
        digest.update((identity.session.len() as u64).to_be_bytes());
        digest.update(identity.session.as_bytes());
        digest.update((identity.tool_call.len() as u64).to_be_bytes());
        digest.update(identity.tool_call.as_bytes());
        digest.update(identity.request_id.as_bytes());
        format!("{prefix}-{}", hex::encode(digest.finalize()))
    }

    async fn change(
        &self,
        task: &Binding,
        request: &api::RequestPermission,
        key: &str,
        action: Action,
    ) -> Result<(), ErrorCode> {
        self.board
            .change_task(api::ChangeTaskRequest {
                board_id: self.board_id.clone(),
                task_id: task.task_id.clone(),
                idempotency_key: Some(Self::idempotency_key(key, request)),
                action: Some(action),
                ..Default::default()
            })
            .await
            .map(|_| ())
            .map_err(|error| {
                tracing::warn!(%error, key, "Board permission mutation failed");
                error.code
            })
    }

    async fn read(&self, task: &Binding) -> Result<Option<api::TaskPermission>, PermissionError> {
        let thread = self
            .board
            .get_thread(api::GetThreadRequest {
                board_id: self.board_id.clone(),
                thread_id: task.thread_id.clone(),
                ..Default::default()
            })
            .await
            .map_err(|_| PermissionError::Stale)?
            .into_owned();
        let current = thread
            .task
            .as_option()
            .filter(|current| current.id == task.task_id && current.thread_id == task.thread_id)
            .ok_or(PermissionError::Stale)?;
        Ok(current.permission.as_option().cloned())
    }

    async fn cleanup(&self, task: &Binding, request: &api::RequestPermission, cancel: bool) -> bool {
        if cancel {
            let action = Action::AnswerPermission(Box::new(api::AnswerPermission {
                request_id: request.request_id.clone(),
                epoch: request.epoch,
                session: request.session.clone(),
                tool_call: request.tool_call.clone(),
                cancelled: true,
                ..Default::default()
            }));
            if timeout(self.timeout, self.change(task, request, "permission-cancel", action))
                .await
                .is_err()
            {
                tracing::warn!("Timed out cancelling Board permission request");
            }
        }
        let action = Action::ClearPermission(Box::new(api::ClearPermission {
            request_id: request.request_id.clone(),
            epoch: request.epoch,
            session: request.session.clone(),
            tool_call: request.tool_call.clone(),
            ..Default::default()
        }));
        matches!(
            timeout(self.timeout, self.change(task, request, "permission-clear", action)).await,
            Ok(Ok(()))
        )
    }

    async fn submit(&self, task: &Binding, request: &api::RequestPermission) -> Result<(), ErrorCode> {
        let action = Action::RequestPermission(Box::new(request.clone()));
        self.change(task, request, "permission-request", action).await
    }

    async fn reconcile(&self, task: &Binding, pending: &mut Pending) -> bool {
        let request = &pending.request;
        let Ok(Ok(mut current)) = timeout(self.timeout, self.read(task)).await else {
            return false;
        };
        // An empty read can overtake an in-flight append. Establish its receipt
        // using the original key so a delayed copy cannot reopen the request.
        if matches!(pending.submission, Submission::Uncertain)
            && !current.as_ref().is_some_and(|p| matches_request(request, p))
            && Instant::now() < pending.deadline
        {
            if matches!(
                timeout_at(pending.deadline, self.submit(task, request)).await,
                Ok(Ok(()))
            ) {
                pending.submission = Submission::Accepted;
            }
            // The replay itself may have committed before its reply was lost.
            let Ok(Ok(after_replay)) = timeout(self.timeout, self.read(task)).await else {
                return false;
            };
            current = after_replay;
        }
        let Some(current) = current.filter(|p| matches_request(request, p)) else {
            return !matches!(pending.submission, Submission::Uncertain) || Instant::now() >= pending.deadline;
        };
        pending.submission = Submission::Accepted;
        self.cleanup(
            task,
            request,
            !current.response_cancelled && current.response_option_id.is_empty(),
        )
        .await
    }

    async fn submit_and_wait(
        &self,
        task: &Binding,
        pending: &mut Pending,
    ) -> Result<PermissionChoice, PermissionError> {
        let request = &pending.request;
        pending.submission = Submission::Uncertain;
        if let Err(code) = self.submit(task, request).await {
            // A rejected submission may name another waiter's call. A lost
            // response, on the other hand, may follow a committed write.
            if matches!(
                code,
                ErrorCode::AlreadyExists
                    | ErrorCode::FailedPrecondition
                    | ErrorCode::InvalidArgument
                    | ErrorCode::PermissionDenied
                    | ErrorCode::Unauthenticated
                    | ErrorCode::NotFound
                    | ErrorCode::Aborted
            ) {
                pending.submission = Submission::NoWrite;
            }
            return Err(PermissionError::Stale);
        }
        pending.submission = Submission::Accepted;
        loop {
            if let Ok(current) = self.read(task).await {
                let Some(permission) = current.filter(|current| matches_request(request, current)) else {
                    return Err(PermissionError::Stale);
                };
                if permission.response_cancelled || !permission.response_option_id.is_empty() {
                    let option_id = permission.response_option_id;
                    let cancelled = permission.response_cancelled;
                    if (cancelled && !option_id.is_empty())
                        || (!cancelled && !request.options.iter().any(|option| option.option_id == option_id))
                    {
                        return Err(PermissionError::InvalidOption);
                    }
                    if Instant::now() >= pending.deadline {
                        return Err(PermissionError::TimedOut);
                    }
                    return Ok(PermissionChoice { option_id, cancelled });
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

#[async_trait::async_trait]
impl PermissionResponder for BoardPermissionResponder {
    fn bind_task(&self, task_id: &str, thread_id: &str) {
        BoardPermissionResponder::bind_task(self, task_id, thread_id);
    }

    async fn request(
        &self,
        identity: PermissionIdentity,
        options: Vec<PermissionOption>,
    ) -> Result<PermissionChoice, PermissionError> {
        self.request_with_context(identity, options, String::new()).await
    }

    async fn request_with_context(
        &self,
        identity: PermissionIdentity,
        options: Vec<PermissionOption>,
        operation: String,
    ) -> Result<PermissionChoice, PermissionError> {
        let binding = self
            .binding
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or(PermissionError::Stale)?;
        let mut callbacks = binding.callbacks.try_lock().map_err(|_| PermissionError::Replaced)?;
        let task = &binding;
        if let Some(prior) = &mut callbacks.pending {
            tokio::select! {
                () = binding.cancelled.cancelled() => return Err(PermissionError::Cancelled),
                cleared = self.reconcile(task, prior) => {
                    if !cleared {
                        return Err(PermissionError::Stale);
                    }
                }
            }
            callbacks.pending = None;
        }
        if !callbacks.seen.insert(identity.clone()) {
            return Err(PermissionError::Stale);
        }
        let deadline = Instant::now()
            .checked_add(self.timeout)
            .ok_or(PermissionError::TimedOut)?;
        let expires_at_ms = SystemClock
            .system_time()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|now| now.checked_add(self.timeout))
            .and_then(|expires| u64::try_from(expires.as_millis()).ok())
            .ok_or(PermissionError::TimedOut)?;
        let request = api::RequestPermission {
            request_id: ulid::Ulid::generate().to_string().to_lowercase(),
            expires_at_ms,
            epoch: identity.epoch,
            session: identity.session,
            tool_call: identity.tool_call,
            operation,
            options: options.into_iter().map(board_option).collect(),
            ..Default::default()
        };
        let pending = callbacks.pending.insert(Pending {
            request,
            deadline,
            submission: Submission::NoWrite,
        });
        let result = tokio::select! {
            biased;
            () = binding.cancelled.cancelled() => Err(PermissionError::Cancelled),
            answer = timeout_at(deadline, self.submit_and_wait(task, pending)) =>
                answer.unwrap_or(Err(PermissionError::TimedOut)),
        };
        let cleared = match pending.submission {
            Submission::NoWrite => true,
            Submission::Uncertain => self.reconcile(task, pending).await,
            Submission::Accepted if result == Err(PermissionError::Stale) => true,
            Submission::Accepted => self.cleanup(task, &pending.request, result.is_err()).await,
        };
        if cleared {
            callbacks.pending = None;
        }
        if binding.cancelled.is_cancelled() {
            return Err(PermissionError::Cancelled);
        }
        result
    }

    fn cancel(&self) {
        if let Some(binding) = self.binding.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            binding.cancelled.cancel();
            binding.cancelled = CancellationToken::new();
        }
    }
}
