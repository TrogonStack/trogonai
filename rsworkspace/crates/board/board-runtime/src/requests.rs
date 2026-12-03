use crate::{Store, access::Caller, thread_history::ThreadHistory};
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::kv;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::thread::{ThreadAction, ThreadCommand, ThreadError, ThreadState, VERCEL_POST_KEY_PREFIX};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
struct Binding {
    thread: String,
    reply: Option<String>,
    fingerprint: [u8; 32],
}

impl Binding {
    fn from_command(command: &ThreadCommand) -> Result<Self> {
        Ok(Self {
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
        if command.thread_id.is_empty() {
            command.thread_id.clone_from(&self.thread);
        }
        if let ThreadAction::Reply { id, .. }
        | ThreadAction::ImportSlackReply { id, .. }
        | ThreadAction::ImportConnectorReply { id, .. } = &mut command.action
            && id.is_empty()
            && let Some(reply) = self.reply
        {
            *id = reply;
        }
        ensure!(
            self.thread == command.thread_id && self.fingerprint == command.fingerprint()?,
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
    pub(crate) async fn has_owned_request_binding(&self, board: &str, caller: &Caller, key: &str) -> Result<bool> {
        let Some(value) = self.requests.get(request_slot(board, &caller.actor(), key)?).await? else {
            return Ok(false);
        };
        let _: Binding = serde_json::from_slice(&value)?;
        Ok(true)
    }

    pub(crate) async fn read_owned_bound_post(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
    ) -> Result<Option<(ThreadHistory, String)>> {
        let Some(value) = self.requests.get(request_slot(board, &caller.actor(), key)?).await? else {
            return Ok(None);
        };
        let binding: Binding = serde_json::from_slice(&value)?;
        let message = binding.reply.unwrap_or_else(|| binding.thread.clone());
        let history = self.read_thread_history(board, caller, &binding.thread).await?;
        let landed = history.state.messages.get(&message).is_some_and(|message| {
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
        let Some(binding) = self.requests.get(request_slot(board, owner, key)?).await? else {
            return Ok(None);
        };
        let binding: Binding = serde_json::from_slice(&binding)?;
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
        if let Some(value) = self.requests.get(&slot).await? {
            return serde_json::from_slice::<Binding>(&value)?.resolve(command);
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
        let value = serde_json::to_vec(&Binding::from_command(&candidate)?)?;
        // The immutable assignment survives a crash between reserving a destination and appending.
        match self.requests.create(&slot, value.into()).await {
            Ok(_) => Ok(candidate),
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => {
                let winner = self.requests.get(&slot).await?.context("missing request binding")?;
                serde_json::from_slice::<Binding>(&winner)?.resolve(command)
            }
            Err(error) => Err(error.into()),
        }
    }
}
