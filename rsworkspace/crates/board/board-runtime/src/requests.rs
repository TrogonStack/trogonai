use crate::{Store, access::Caller, constants::LEGACY_REQUESTS_BUCKET, legacy_bucket, thread_history::ThreadHistory};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    request_binding::{BindRequest, RequestBinding, RequestBindingError, RequestBindingState},
    thread::{ThreadAction, ThreadCommand, ThreadError, ThreadState, VERCEL_POST_KEY_PREFIX},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};
use trogonai_proto::board::requests::v1;

/// Legacy KV record shape, decoded only to import it into the request stream.
#[derive(Deserialize)]
struct LegacyBinding {
    thread: String,
    reply: Option<String>,
    fingerprint: [u8; 32],
}

impl From<LegacyBinding> for RequestBinding {
    fn from(legacy: LegacyBinding) -> Self {
        Self {
            thread: legacy.thread,
            reply: legacy.reply,
            fingerprint: legacy.fingerprint,
        }
    }
}

struct Binding(RequestBinding);

impl Binding {
    fn from_command(command: &ThreadCommand) -> Result<RequestBinding> {
        Ok(RequestBinding {
            thread: command.thread_id.clone(),
            reply: match &command.action {
                ThreadAction::Reply { id, .. }
                | ThreadAction::ImportSlackReply { id, .. }
                | ThreadAction::ImportConnectorReply { id, .. } => Some(id.clone()),
                _ => None,
            },
            fingerprint: command.fingerprint()?,
        })
    }

    fn resolve(self, mut command: ThreadCommand) -> Result<ThreadCommand> {
        let Self(binding) = self;
        if command.thread_id.is_empty() {
            command.thread_id.clone_from(&binding.thread);
        }
        if let ThreadAction::Reply { id, .. }
        | ThreadAction::ImportSlackReply { id, .. }
        | ThreadAction::ImportConnectorReply { id, .. } = &mut command.action
            && id.is_empty()
            && let Some(reply) = binding.reply
        {
            *id = reply;
        }
        ensure!(
            binding.thread == command.thread_id && binding.fingerprint == command.fingerprint()?,
            ThreadError::KeyConflict
        );
        Ok(command)
    }
}

fn generate_ids(mut command: ThreadCommand) -> ThreadCommand {
    let id = |prefix| format!("{prefix}-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    if command.thread_id.is_empty() {
        command.thread_id = id("thr");
    }
    if let ThreadAction::Reply { id: reply, .. }
    | ThreadAction::ImportSlackReply { id: reply, .. }
    | ThreadAction::ImportConnectorReply { id: reply, .. } = &mut command.action
        && reply.is_empty()
    {
        *reply = id("msg");
    }
    command
}

fn request_slot(board: &str, owner: &str, key: &str) -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(serde_json::to_vec(&(board, owner, key))?)))
}

impl Store {
    /// Appends one binding to a request key stream. Domain rejections come back in the inner result.
    async fn run_request(&self, command: &BindRequest) -> Result<Result<RequestBindingState, RequestBindingError>> {
        let store = self.requests.store()?;
        let result = Box::pin(
            CommandExecution::new(&store, command)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(out) => Ok(Ok(out.state)),
            Err(CommandError::Decide(error) | CommandError::Evolve(error)) => Ok(Err(error)),
            Err(error) => Err(error.into()),
        }
    }

    /// Reads the binding for one request slot, importing its legacy stored record once.
    async fn request_binding(&self, slot: &str) -> Result<Option<RequestBinding>> {
        let state = self
            .requests
            .state::<RequestBindingState, v1::RequestEvent>(slot)
            .await?;
        if let Some(binding) = state.binding() {
            return Ok(Some(binding.clone()));
        }
        let Some(kv) = legacy_bucket::open(self.requests.js(), LEGACY_REQUESTS_BUCKET).await? else {
            return Ok(None);
        };
        let Some(bytes) = kv.get(slot).await? else {
            return Ok(None);
        };
        let legacy: LegacyBinding = serde_json::from_slice(&bytes)?;
        let command = BindRequest {
            key: slot.to_owned(),
            binding: legacy.into(),
            imported: true,
        };
        Box::pin(self.bind_slot(&command)).await.map(Some)
    }

    /// Binds a slot, or returns the binding that already won it. Bindings are never removed.
    async fn bind_slot(&self, command: &BindRequest) -> Result<RequestBinding> {
        match self.run_request(command).await? {
            Ok(state) => state.binding().cloned().context("missing request binding"),
            Err(RequestBindingError::AlreadyBound) => self
                .requests
                .state::<RequestBindingState, v1::RequestEvent>(&command.key)
                .await?
                .binding()
                .cloned()
                .context("missing request binding"),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn has_owned_request_binding(&self, board: &str, caller: &Caller, key: &str) -> Result<bool> {
        let slot = request_slot(board, &caller.actor(), key)?;
        Ok(Box::pin(self.request_binding(&slot)).await?.is_some())
    }

    pub(crate) async fn read_owned_bound_post(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
    ) -> Result<Option<(ThreadHistory, String)>> {
        let slot = request_slot(board, &caller.actor(), key)?;
        let Some(binding) = Box::pin(self.request_binding(&slot)).await? else {
            return Ok(None);
        };
        let message = binding.reply.unwrap_or_else(|| binding.thread.clone());
        let history = self.read_thread_history(board, caller, &binding.thread).await?;
        let landed = history.state.message(&message).is_some_and(|message| {
            caller.authored_message(&message.author)
                && history.state.receipt_message_id(&message.author, key) == Some(&message.id)
        });
        Ok(landed.then_some((history, message)))
    }

    pub async fn read_vercel_post(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
    ) -> Result<Option<(ThreadHistory, String)>> {
        let key = format!("{VERCEL_POST_KEY_PREFIX}{id}");
        self.read_bound_post(board, caller, "", &key).await
    }

    pub(crate) async fn read_bound_post(
        &self,
        board: &str,
        caller: &Caller,
        owner: &str,
        key: &str,
    ) -> Result<Option<(ThreadHistory, String)>> {
        let slot = request_slot(board, owner, key)?;
        let Some(binding) = Box::pin(self.request_binding(&slot)).await? else {
            return Ok(None);
        };
        let message = binding.reply.unwrap_or_else(|| binding.thread.clone());
        let history = self.read_thread_history(board, caller, &binding.thread).await?;
        let landed = history.state.receipt_message_id(&caller.actor(), key) == Some(&message);
        Ok(landed.then_some((history, message)))
    }

    pub(crate) async fn bind_request(
        &self,
        board: &str,
        command: ThreadCommand,
        current: &ThreadState,
    ) -> Result<ThreadCommand> {
        self.bind_request_for_owner(board, command, current, None).await
    }

    pub(crate) async fn bind_request_for_owner(
        &self,
        board: &str,
        command: ThreadCommand,
        current: &ThreadState,
        owner: Option<&str>,
    ) -> Result<ThreadCommand> {
        let Some(key) = &command.idempotency_key else {
            return Ok(generate_ids(command));
        };
        ensure!(!key.trim().is_empty(), ThreadError::Invalid("idempotency key"));
        let owner = owner.unwrap_or_else(|| {
            if command.is_vercel_post() {
                ""
            } else {
                command.actor.as_str()
            }
        });
        let slot = request_slot(board, owner, key)?;
        if let Some(binding) = Box::pin(self.request_binding(&slot)).await? {
            return Binding(binding).resolve(command);
        }
        let candidate = generate_ids(command.clone());
        self.schemas.check_action(&candidate.action).await?;
        match current.decide(&candidate) {
            // Graph execution derives completed dependencies from the current queue projection.
            Ok(events) if events.is_empty() && !crate::tasks::changes_dependencies(&candidate.action) => {
                return Err(ThreadError::NoChange.into());
            }
            Ok(_) => (),
            Err(ThreadError::AlreadyApplied { .. }) => (),
            Err(error) => return Err(error.into()),
        }
        // The immutable binding survives a crash between reserving a destination and appending.
        let bind = BindRequest {
            key: slot,
            binding: Binding::from_command(&candidate)?,
            imported: false,
        };
        let winner = Box::pin(self.bind_slot(&bind)).await?;
        if winner == bind.binding {
            Ok(candidate)
        } else {
            Binding(winner).resolve(command)
        }
    }
}
