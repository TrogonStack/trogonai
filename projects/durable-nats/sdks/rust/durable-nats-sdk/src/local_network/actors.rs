//! Local implementation of the actor inbox, ordered with live object turns.
use super::{err, ok, LocalState};
use crate::canonical::MAX_SAFE_INTEGER;
use crate::objects::ActorStatus;
use crate::wire::Value;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};
use std::collections::HashMap;

const KIND: &str = "object.invoke";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    name: String,
    key: Option<String>,
    invocation_id: Option<String>,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Action {
    Submit {
        method: String,
        input: Value,
        max_attempts: Option<u32>,
    },
    Get {},
    Cancel {},
    Suspend {
        turn_token: Option<String>,
        wait_id: String,
    },
    Resume {
        wait_id: Option<String>,
        value: Option<Value>,
    },
    Steer {
        #[serde(default)]
        turn_token: Option<String>,
        instruction: Value,
    },
    Send {
        turn_token: Option<String>,
        message_id: String,
        target_name: String,
        target_key: String,
        payload: Value,
    },
    Claim {
        method: String,
        lease_ms: u32,
    },
    Renew {
        turn_token: String,
        lease_ms: u32,
    },
    Checkpoint {
        turn_token: String,
        checkpoint_index: u32,
        state: Value,
        progress: Value,
        #[serde(default)]
        messages: Vec<ActorMessage>,
    },
    Complete {
        turn_token: String,
        checkpoint_index: u32,
        state: Value,
        result: Value,
        #[serde(default)]
        messages: Vec<ActorMessage>,
    },
    Fail {
        turn_token: String,
        retryable: bool,
    },
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ActorMessage {
    message_id: String,
    target_name: String,
    target_key: String,
    payload: Value,
}

fn identifier(s: &str) -> bool {
    !s.is_empty() && !s.contains('\0')
}

fn payload(value: &Value) -> bool {
    value.data.as_deref().is_some_and(identifier)
}

fn message_valid(message: &ActorMessage) -> bool {
    identifier(&message.message_id)
        && identifier(&message.target_name)
        && identifier(&message.target_key)
        && payload(&message.payload)
}

impl Request {
    fn valid(&self) -> bool {
        if !identifier(&self.name) {
            return false;
        }
        if let Action::Claim { method, lease_ms } = &self.action {
            return self.key.is_none()
                && self.invocation_id.is_none()
                && identifier(method)
                && (1000..=300_000).contains(lease_ms);
        }
        if !self.key.as_deref().is_some_and(identifier)
            || !self.invocation_id.as_deref().is_some_and(identifier)
        {
            return false;
        }
        match &self.action {
            Action::Submit {
                method,
                input,
                max_attempts,
            } => {
                identifier(method)
                    && payload(input)
                    && (1..=100).contains(&max_attempts.unwrap_or(3))
            }
            Action::Get {} | Action::Cancel {} => true,
            Action::Suspend {
                turn_token,
                wait_id,
            } => turn_token.as_deref().is_none_or(identifier) && identifier(wait_id),
            Action::Resume { wait_id, value } => {
                wait_id.as_deref().is_none_or(identifier) && value.as_ref().is_none_or(payload)
            }
            Action::Steer {
                turn_token,
                instruction,
            } => turn_token.as_deref().is_none_or(identifier) && payload(instruction),
            Action::Send {
                turn_token,
                message_id,
                target_name,
                target_key,
                payload: message_payload,
            } => {
                turn_token.as_deref().is_none_or(identifier)
                    && identifier(message_id)
                    && identifier(target_name)
                    && identifier(target_key)
                    && payload(message_payload)
            }
            Action::Renew {
                turn_token,
                lease_ms,
            } => identifier(turn_token) && (1000..=300_000).contains(lease_ms),
            Action::Checkpoint {
                turn_token,
                state,
                progress,
                messages,
                ..
            } => {
                identifier(turn_token)
                    && payload(state)
                    && payload(progress)
                    && messages.iter().all(message_valid)
            }
            Action::Complete {
                turn_token,
                state,
                result,
                messages,
                ..
            } => {
                identifier(turn_token)
                    && payload(state)
                    && payload(result)
                    && messages.iter().all(message_valid)
            }
            Action::Fail { turn_token, .. } => identifier(turn_token),
            Action::Claim { .. } => unreachable!(),
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    name: String,
    key: String,
    invocation_id: String,
    sequence: u32,
    method: String,
    input: Value,
    status: ActorStatus,
    attempt: u32,
    max_attempts: u32,
    checkpoint_index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wait_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    steering: Option<Value>,
}

#[derive(Clone, Serialize)]
struct Lease {
    token: String,
    expires_at: i64,
}

#[derive(Clone, Serialize)]
struct Entry {
    accepted_at: i64,
    record: Record,
    lease: Option<Lease>,
    attempt_ended: bool,
    // Only a claim exposes the value. Keep it until the worker commits progress.
    resume_value: Option<Value>,
}

impl Entry {
    fn fail(&mut self, retryable: bool) {
        self.lease = None;
        self.attempt_ended = true;
        self.record.status = if retryable && self.record.attempt < self.record.max_attempts {
            ActorStatus::Queued
        } else {
            self.resume_value = None;
            ActorStatus::Failed
        };
    }

    fn owns(&self, token: &str) -> bool {
        self.lease
            .as_ref()
            .is_some_and(|lease| lease.token == token)
    }
}

#[derive(Clone, Serialize)]
pub(super) struct Inbox {
    origin: String,
    entries: Vec<Entry>,
}

impl Inbox {
    fn head(&self) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| !entry.record.status.is_terminal())
    }

    pub(super) fn expire(&mut self, now: i64) {
        if let Some(index) = self.head() {
            let entry = &mut self.entries[index];
            if entry
                .lease
                .as_ref()
                .is_some_and(|lease| lease.expires_at <= now)
            {
                entry.fail(true);
            }
        }
    }

    pub(super) fn barrier(&self) -> (u32, Option<u32>) {
        (
            self.entries.last().map_or(0, |e| e.record.sequence),
            self.head().map(|i| self.entries[i].record.sequence),
        )
    }
}

fn claim(
    local: &mut LocalState,
    origin: &str,
    corr_id: &str,
    name: &str,
    method: &str,
    lease_ms: u32,
    now: i64,
) -> String {
    let candidate = local
        .actors
        .iter()
        .filter_map(|(address, inbox)| {
            let index = inbox.head()?;
            let head = &inbox.entries[index];
            if inbox.origin != origin
                || head.record.name != name
                || head.record.method != method
                || head.record.status != ActorStatus::Queued
                || local
                    .object_turns
                    .get(address)
                    .is_some_and(|turn| turn.expires_at > now)
                || local
                    .object_waiters
                    .get(address)
                    .and_then(|queue| queue.iter().find(|w| w.expires_at > now))
                    .is_some_and(|w| w.after_sequence < head.record.sequence)
            {
                return None;
            }
            Some((head.accepted_at, &head.record.key, address, index))
        })
        .min();
    let Some((_, _, address, index)) = candidate else {
        return ok(KIND, corr_id, json!({"status":"idle"}));
    };
    let address = address.clone();
    let Some(next) = local.last_turn_token.checked_add(1) else {
        return err(KIND, corr_id, 409, "turn tokens exhausted");
    };
    local.last_turn_token = next;
    let entry = &mut local
        .actors
        .get_mut(&address)
        .expect("eligible inbox")
        .entries[index];
    let token = next.to_string();
    entry.record.status = ActorStatus::Running;
    if entry.record.attempt == 0 || entry.attempt_ended {
        entry.record.attempt += 1;
    }
    entry.attempt_ended = false;
    entry.lease = Some(Lease {
        token: token.clone(),
        expires_at: now.saturating_add(lease_ms.into()),
    });
    let mut reply = json!(entry.record);
    reply["turnToken"] = json!(token);
    if let Some(object) = local.objects.get(&address) {
        reply["state"] = json!(object.state);
    }
    if let Some(value) = &entry.resume_value {
        reply["resumeValue"] = json!(value);
    }
    entry.record.steering = None;
    ok(KIND, corr_id, reply)
}

pub(super) fn invoke(
    local: &mut LocalState,
    origin: &str,
    corr_id: &str,
    data: &Json,
    now: i64,
) -> String {
    let request = match serde_json::from_value::<Request>(data.clone()) {
        Ok(request) if request.valid() => request,
        _ => return err(KIND, corr_id, 400, "invalid actor invocation"),
    };
    let Request {
        name,
        key,
        invocation_id,
        action,
    } = request;
    if let Action::Claim { method, lease_ms } = action {
        return claim(local, origin, corr_id, &name, &method, lease_ms, now);
    }
    let key = key.expect("validated key");
    let id = invocation_id.expect("validated invocation id");
    let address = json!([origin, name, key]).to_string();
    let conflict = |code: &str| err(KIND, corr_id, 409, code);
    if let Action::Submit {
        method,
        mut input,
        max_attempts,
    } = action
    {
        let inbox = local.actors.entry(address).or_insert_with(|| Inbox {
            origin: origin.to_owned(),
            entries: vec![],
        });
        let max_attempts = max_attempts.unwrap_or(3);
        input.headers = input.headers.filter(|headers| !headers.is_empty());
        if let Some(old) = inbox.entries.iter().find(|e| e.record.invocation_id == id) {
            if old.record.method != method
                || old.record.input.data != input.data
                || old.record.input.headers != input.headers
                || old.record.max_attempts != max_attempts
            {
                return conflict("invocation_conflict");
            }
            return ok(KIND, corr_id, json!(old.record));
        }
        let Some(sequence) = inbox.barrier().0.checked_add(1) else {
            return conflict("sequence_exhausted");
        };
        let record = Record {
            name,
            key,
            invocation_id: id,
            sequence,
            method,
            input,
            status: ActorStatus::Queued,
            attempt: 0,
            max_attempts,
            checkpoint_index: 0,
            progress: None,
            result: None,
            wait_id: None,
            steering: None,
        };
        let reply = ok(KIND, corr_id, json!(record));
        inbox.entries.push(Entry {
            accepted_at: now,
            record,
            lease: None,
            attempt_ended: false,
            resume_value: None,
        });
        return reply;
    }
    let Some(entry) = local.actors.get_mut(&address).and_then(|inbox| {
        inbox
            .entries
            .iter_mut()
            .find(|e| e.record.invocation_id == id)
    }) else {
        return err(KIND, corr_id, 404, "invocation not found");
    };
    match action {
        Action::Get {} => (),
        Action::Cancel {} => {
            if !entry.record.status.is_terminal() {
                entry.record.status = ActorStatus::Cancelled;
                entry.record.wait_id = None;
                entry.resume_value = None;
                entry.lease = None;
            }
        }
        Action::Suspend {
            turn_token,
            wait_id,
        } => {
            if turn_token
                .as_deref()
                .is_some_and(|token| !entry.owns(token))
                || (turn_token.is_none() && entry.record.status != ActorStatus::Queued)
            {
                return conflict("turn_lost");
            }
            entry.record.status = ActorStatus::Suspended;
            entry.record.wait_id = Some(wait_id);
            if turn_token.is_some() {
                entry.resume_value = None;
            }
            entry.lease = None;
        }
        Action::Resume { wait_id, value } => {
            if entry.record.status != ActorStatus::Suspended
                || wait_id.is_none()
                || entry.record.wait_id != wait_id
            {
                return conflict("not_suspended");
            }
            if entry.resume_value.is_some() && value.is_some() {
                return conflict("resume_pending");
            }
            entry.record.status = ActorStatus::Queued;
            entry.record.wait_id = None;
            if value.is_some() {
                entry.resume_value = value;
            }
        }
        Action::Steer {
            turn_token,
            instruction,
        } => {
            if entry.record.status.is_terminal() {
                return conflict("invocation_finished");
            }
            if turn_token
                .as_deref()
                .is_some_and(|token| !entry.owns(token))
            {
                return conflict("turn_lost");
            }
            entry.record.steering = Some(instruction);
        }
        Action::Send {
            turn_token,
            message_id,
            target_name,
            target_key,
            payload,
        } => {
            if turn_token
                .as_deref()
                .is_some_and(|token| !entry.owns(token))
            {
                return conflict("turn_lost");
            }
            let intent = json!({
                "messageId": message_id,
                "sourceName": name,
                "sourceKey": key,
                "targetName": target_name,
                "targetKey": target_key,
                "payload": payload,
            });
            if let Some(existing) = local.actor_messages.get(&message_id) {
                if existing["targetName"] != intent["targetName"]
                    || existing["targetKey"] != intent["targetKey"]
                    || existing["payload"] != intent["payload"]
                {
                    return conflict("message_conflict");
                }
            } else {
                local.actor_messages.insert(message_id, intent);
            }
        }
        Action::Renew {
            turn_token,
            lease_ms,
        } => {
            let Some(lease) = entry
                .lease
                .as_mut()
                .filter(|lease| lease.token == turn_token)
            else {
                return conflict("turn_lost");
            };
            lease.expires_at = now.saturating_add(lease_ms.into());
        }
        Action::Fail {
            turn_token,
            retryable,
        } => {
            if !entry.owns(&turn_token) {
                return conflict("turn_lost");
            }
            entry.resume_value = None;
            entry.fail(retryable);
        }
        Action::Checkpoint {
            ref turn_token,
            checkpoint_index,
            ref state,
            ref messages,
            ..
        }
        | Action::Complete {
            ref turn_token,
            checkpoint_index,
            ref state,
            ref messages,
            ..
        } => {
            if !entry.owns(turn_token) || entry.record.checkpoint_index != checkpoint_index {
                return conflict("turn_lost");
            }
            if local
                .objects
                .get(&address)
                .is_some_and(|o| o.version >= MAX_SAFE_INTEGER)
            {
                return conflict("version_exhausted");
            }
            if messages.iter().any(|message| !message_valid(message)) {
                return err(KIND, corr_id, 400, "invalid actor message");
            }
            let mut intents = HashMap::new();
            for message in messages {
                let intent = json!({
                    "messageId": message.message_id,
                    "sourceName": name,
                    "sourceKey": key,
                    "targetName": message.target_name,
                    "targetKey": message.target_key,
                    "payload": message.payload,
                });
                if let Some(existing) = local
                    .actor_messages
                    .get(&message.message_id)
                    .or_else(|| intents.get(&message.message_id))
                {
                    if existing["targetName"] != intent["targetName"]
                        || existing["targetKey"] != intent["targetKey"]
                        || existing["payload"] != intent["payload"]
                    {
                        return conflict("message_conflict");
                    }
                } else {
                    intents.insert(message.message_id.clone(), intent);
                }
            }
            let is_checkpoint = matches!(&action, Action::Checkpoint { .. });
            if is_checkpoint && checkpoint_index == u32::MAX {
                return conflict("checkpoint_exhausted");
            }
            for (message_id, intent) in intents {
                local.actor_messages.entry(message_id).or_insert(intent);
            }
            entry.resume_value = None;
            match action {
                Action::Checkpoint { progress, .. } => {
                    let Some(next) = checkpoint_index.checked_add(1) else {
                        return conflict("checkpoint_exhausted");
                    };
                    entry.record.checkpoint_index = next;
                    entry.record.progress = Some(progress);
                }
                Action::Complete { result, .. } => {
                    entry.record.result = Some(result);
                    entry.record.status = ActorStatus::Succeeded;
                    entry.lease = None;
                }
                _ => unreachable!(),
            }
            let object = local.objects.entry(address).or_default();
            object.version += 1;
            object.state = state.clone();
        }
        Action::Submit { .. } | Action::Claim { .. } => unreachable!(),
    }
    ok(KIND, corr_id, json!(entry.record))
}
