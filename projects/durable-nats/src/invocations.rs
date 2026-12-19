//! A durable invocation keeps its place across worker attempts. Actor tasks
//! live in a separate namespace so workflow APIs cannot acquire or settle them.
use crate::protocol::{new_corr_id, response, Value, MAX_OBJECT_VERSION};
use crate::store::{ActorMessageIntent, OriginState, StoredTask};
use crate::tasks::{acquire_task, mark_pending};
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue};
use std::collections::{HashMap, VecDeque};

const KIND: &str = "object.invoke";
/// Messages committed by an actor are delivered as ordinary durable calls to
/// this handler. Keeping one well-known method makes a message addressable by
/// actor name and key while retaining the sender's opaque payload unchanged.
pub(crate) const MESSAGE_METHOD: &str = "message";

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
        #[serde(default)]
        turn_token: Option<String>,
        wait_id: String,
    },
    Resume {
        #[serde(default)]
        wait_id: Option<String>,
        #[serde(default)]
        value: Option<Value>,
    },
    Steer {
        #[serde(default)]
        turn_token: Option<String>,
        instruction: Value,
    },
    Send {
        #[serde(default)]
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

#[derive(Debug, Clone, Deserialize)]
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
                ..
            } => identifier(turn_token) && payload(state) && payload(progress),
            Action::Complete {
                turn_token,
                state,
                result,
                ..
            } => identifier(turn_token) && payload(state) && payload(result),
            Action::Fail { turn_token, .. } => identifier(turn_token),
            Action::Claim { .. } => unreachable!(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Inbox {
    last_sequence: u32,
    pending: VecDeque<String>,
    records: HashMap<String, Invocation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Invocation {
    sequence: u32,
    accepted_at: i64,
    method: String,
    input: Value,
    max_attempts: u32,
    task: StoredTask,
    checkpoint_index: u32,
    progress: Option<Value>,
    result: Option<Value>,
    #[serde(default)]
    wait_id: Option<String>,
    #[serde(default)]
    steering: Option<Value>,
    #[serde(default)]
    resume_value: Option<Value>,
}

impl Invocation {
    fn end_attempt(&mut self, retry: bool) {
        self.task.timeout_at = None;
        mark_pending(&mut self.task);
        if !retry || self.task.attempt.unwrap_or(0) >= self.max_attempts.into() {
            self.task.state = "failed".into();
        }
    }

    fn terminal(&self) -> bool {
        !matches!(
            self.task.state.as_str(),
            "pending" | "acquired" | "suspended"
        )
    }

    fn owns(&self, token: &str) -> bool {
        self.task.state == "acquired" && self.task.pid.as_deref() == Some(token)
    }

    fn reply(
        &self,
        corr_id: &str,
        name: &str,
        key: &str,
        grant: bool,
        state: Option<&Value>,
    ) -> Vec<u8> {
        let status = match self.task.state.as_str() {
            "pending" => "queued",
            "acquired" => "running",
            other => other,
        };
        let mut record = json!({
            "name": name, "key": key, "invocationId": self.task.id,
            "sequence": self.sequence, "method": self.method, "input": self.input,
            "status": status, "attempt": self.task.attempt.unwrap_or(0),
            "maxAttempts": self.max_attempts, "checkpointIndex": self.checkpoint_index,
        });
        if let Some(progress) = &self.progress {
            record["progress"] = json!(progress);
        }
        if let Some(result) = &self.result {
            record["result"] = json!(result);
        }
        if let Some(wait_id) = &self.wait_id {
            record["waitId"] = json!(wait_id);
        }
        if !grant {
            if let Some(steering) = &self.steering {
                record["steering"] = json!(steering);
            }
        }
        if grant {
            record["turnToken"] = json!(self.task.pid);
            if let Some(state) = state {
                record["state"] = json!(state);
            }
            if let Some(steering) = &self.steering {
                record["steering"] = json!(steering);
            }
            if let Some(value) = &self.resume_value {
                record["resumeValue"] = json!(value);
            }
        }
        response(KIND, corr_id, 200, record)
    }
}

impl Inbox {
    fn head(&self) -> Option<&Invocation> {
        self.records.get(self.pending.front()?)
    }

    // Only the head can be acquired. Expiry is projected on the next read,
    // claim or competing write, even if the previous worker disappeared.
    fn expire(&mut self, now: i64) {
        let Some(id) = self.pending.front() else {
            return;
        };
        let head = self.records.get_mut(id).expect("retained head");
        if head.task.timeout_at.is_some_and(|deadline| deadline <= now) {
            head.end_attempt(true);
            if head.terminal() {
                self.pending.pop_front();
            }
        }
    }
}

/// Moves committed actor message intents into recipient inboxes.
///
/// A message is first persisted in `actor_messages` together with the sender's
/// state update. This pass is deliberately synchronous with the next origin
/// mutation. It therefore covers both the normal request path and recovery of
/// an intent left by an older engine process. The message ID is also the
/// recipient invocation ID, so retrying the pass is idempotent.
pub(crate) fn dispatch_messages(origin: &mut OriginState, now: i64) -> usize {
    let mut intents: Vec<ActorMessageIntent> = origin
        .actor_messages
        .values()
        .filter(|intent| !intent.delivered)
        .cloned()
        .collect();
    // HashMap iteration order is intentionally unspecified. Stable ordering
    // keeps two recovery attempts from assigning different FIFO positions to
    // intents that were committed by one checkpoint.
    intents.sort_by(|left, right| left.message_id.cmp(&right.message_id));

    let mut delivered = 0;
    for intent in intents {
        let inbox = origin
            .actor_inboxes
            .entry(intent.target_name.clone())
            .or_default()
            .entry(intent.target_key.clone())
            .or_default();
        inbox.expire(now);

        if let Some(existing) = inbox.records.get(&intent.message_id) {
            // A recipient invocation may have been created before the
            // dispatcher persisted its acknowledgement. Matching records are
            // safe to acknowledge again. A conflicting record stays pending
            // so operators can inspect the collision instead of silently
            // delivering a different message.
            if existing.method == MESSAGE_METHOD
                && existing.input.data == intent.payload.data
                && existing.input.headers == intent.payload.headers
            {
                if let Some(stored) = origin.actor_messages.get_mut(&intent.message_id) {
                    stored.delivered = true;
                    delivered += 1;
                }
            }
            continue;
        }

        let Some(sequence) = inbox.last_sequence.checked_add(1) else {
            continue;
        };
        inbox.last_sequence = sequence;
        inbox.pending.push_back(intent.message_id.clone());
        inbox.records.insert(
            intent.message_id.clone(),
            Invocation {
                sequence,
                accepted_at: now,
                method: MESSAGE_METHOD.to_owned(),
                input: intent.payload,
                max_attempts: 3,
                task: StoredTask::pending(intent.message_id.clone(), None),
                checkpoint_index: 0,
                progress: None,
                result: None,
                wait_id: None,
                steering: None,
                resume_value: None,
            },
        );
        if let Some(stored) = origin.actor_messages.get_mut(&intent.message_id) {
            stored.delivered = true;
            delivered += 1;
        }
    }
    delivered
}

pub(crate) fn barrier(
    origin: &mut OriginState,
    name: &str,
    key: &str,
    now: i64,
) -> (u32, Option<u32>) {
    let Some(inbox) = origin
        .actor_inboxes
        .get_mut(name)
        .and_then(|keys| keys.get_mut(key))
    else {
        return (0, None);
    };
    inbox.expire(now);
    (inbox.last_sequence, inbox.head().map(|h| h.sequence))
}

fn claim(
    origin: &mut OriginState,
    corr_id: &str,
    name: &str,
    method: &str,
    lease_ms: u32,
    now: i64,
) -> Vec<u8> {
    let idle = || response(KIND, corr_id, 200, json!({"status":"idle"}));
    let Some(keys) = origin.actor_inboxes.get_mut(name) else {
        return idle();
    };
    let turns = &mut origin.object_turns;
    turns.expire(now);
    let candidate = keys
        .iter_mut()
        .filter_map(|(key, inbox)| {
            inbox.expire(now);
            let head = inbox.head()?;
            if head.task.state != "pending"
                || head.method != method
                || turns.active(name, key, now).is_some()
                || turns
                    .queue(name, key)
                    .first()
                    .is_some_and(|w| w.after_sequence < head.sequence)
            {
                return None;
            }
            Some((head.accepted_at, key))
        })
        .min();
    let Some((_, key)) = candidate else {
        return idle();
    };
    let key = key.clone();
    let inbox = keys.get_mut(&key).expect("eligible inbox");
    let head = inbox
        .records
        .get_mut(inbox.pending.front().expect("head id"))
        .expect("retained head");
    acquire_task(&mut head.task, new_corr_id(), lease_ms.into());
    head.task.timeout_at = Some(now.saturating_add(lease_ms.into()));
    let state = origin
        .objects
        .get(name)
        .and_then(|objects| objects.get(&key))
        .map(|o| &o.state);
    let reply = head.reply(corr_id, name, &key, true, state);
    head.steering = None;
    head.resume_value = None;
    reply
}

fn conflict(corr_id: &str, code: &str) -> Vec<u8> {
    response(KIND, corr_id, 409, json!({"code":code,"message":code}))
}

pub(crate) fn handle(origin: &mut OriginState, corr_id: &str, raw: &RawValue, now: i64) -> Vec<u8> {
    let request = match serde_json::from_str::<Request>(raw.get()) {
        Ok(request) if request.valid() => request,
        _ => return response(KIND, corr_id, 400, "invalid actor invocation"),
    };
    let Request {
        name,
        key,
        invocation_id,
        action,
    } = request;
    if let Action::Claim { method, lease_ms } = action {
        return claim(origin, corr_id, &name, &method, lease_ms, now);
    }
    let key = key.expect("validated key");
    let id = invocation_id.expect("validated invocation id");
    let missing = || response(KIND, corr_id, 404, "invocation not found");
    if let Action::Submit {
        method,
        mut input,
        max_attempts,
    } = action
    {
        let inbox = origin
            .actor_inboxes
            .entry(name.clone())
            .or_default()
            .entry(key.clone())
            .or_default();
        inbox.expire(now);
        let max_attempts = max_attempts.unwrap_or(3);
        input.headers = input.headers.filter(|headers| !headers.is_empty());
        if let Some(old) = inbox.records.get(&id) {
            if old.method != method
                || old.input.data != input.data
                || old.input.headers != input.headers
                || old.max_attempts != max_attempts
            {
                return conflict(corr_id, "invocation_conflict");
            }
            return old.reply(corr_id, &name, &key, false, None);
        }
        let Some(sequence) = inbox.last_sequence.checked_add(1) else {
            return conflict(corr_id, "sequence_exhausted");
        };
        inbox.last_sequence = sequence;
        inbox.pending.push_back(id.clone());
        let entry = inbox.records.entry(id.clone()).or_insert(Invocation {
            sequence,
            accepted_at: now,
            method,
            input,
            max_attempts,
            task: StoredTask::pending(id, None),
            checkpoint_index: 0,
            progress: None,
            result: None,
            wait_id: None,
            steering: None,
            resume_value: None,
        });
        return entry.reply(corr_id, &name, &key, false, None);
    }
    let Some(inbox) = origin
        .actor_inboxes
        .get_mut(&name)
        .and_then(|keys| keys.get_mut(&key))
    else {
        return missing();
    };
    inbox.expire(now);
    let Some(entry) = inbox.records.get_mut(&id) else {
        return missing();
    };
    let was_terminal = entry.terminal();
    match action {
        Action::Get {} => (),
        Action::Cancel {} => {
            if !entry.terminal() {
                entry.task.state = "cancelled".into();
            }
        }
        Action::Suspend {
            turn_token,
            wait_id,
        } => {
            if turn_token
                .as_deref()
                .is_some_and(|token| !entry.owns(token))
                || (turn_token.is_none() && entry.task.state != "pending")
            {
                return conflict(corr_id, "turn_lost");
            }
            entry.task.state = "suspended".into();
            entry.task.timeout_at = None;
            entry.task.ttl = None;
            entry.task.pid = None;
            entry.wait_id = Some(wait_id);
        }
        Action::Resume { wait_id, value } => {
            if entry.task.state != "suspended"
                || wait_id
                    .as_ref()
                    .is_some_and(|wait| entry.wait_id.as_ref() != Some(wait))
            {
                return conflict(corr_id, "not_suspended");
            }
            mark_pending(&mut entry.task);
            entry.wait_id = None;
            entry.resume_value = value;
        }
        Action::Steer {
            turn_token,
            instruction,
        } => {
            if entry.terminal() {
                return conflict(corr_id, "invocation_finished");
            }
            if turn_token
                .as_deref()
                .is_some_and(|token| !entry.owns(token))
            {
                return conflict(corr_id, "turn_lost");
            }
            entry.steering = Some(instruction);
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
                return conflict(corr_id, "turn_lost");
            }
            let intent = ActorMessageIntent {
                message_id: message_id.clone(),
                source_name: name.clone(),
                source_key: key.clone(),
                target_name,
                target_key,
                payload,
                delivered: false,
            };
            if let Some(existing) = origin.actor_messages.get(&message_id) {
                if existing.target_name != intent.target_name
                    || existing.target_key != intent.target_key
                    || existing.payload.data != intent.payload.data
                {
                    return conflict(corr_id, "message_conflict");
                }
            } else {
                origin.actor_messages.insert(message_id, intent);
            }
        }
        Action::Renew {
            turn_token,
            lease_ms,
        } => {
            if !entry.owns(&turn_token) {
                return conflict(corr_id, "turn_lost");
            }
            entry.task.ttl = Some(lease_ms.into());
            entry.task.timeout_at = Some(now.saturating_add(lease_ms.into()));
        }
        Action::Fail {
            turn_token,
            retryable,
        } => {
            if !entry.owns(&turn_token) {
                return conflict(corr_id, "turn_lost");
            }
            entry.end_attempt(retryable);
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
            if !entry.owns(turn_token) || checkpoint_index != entry.checkpoint_index {
                return conflict(corr_id, "turn_lost");
            }
            let object = origin
                .objects
                .entry(name.clone())
                .or_default()
                .entry(key.clone())
                .or_default();
            if object.version >= MAX_OBJECT_VERSION {
                return conflict(corr_id, "version_exhausted");
            }
            for message in messages {
                if !message_valid(message) {
                    return response(KIND, corr_id, 400, "invalid actor message");
                }
                let intent = ActorMessageIntent {
                    message_id: message.message_id.clone(),
                    source_name: name.clone(),
                    source_key: key.clone(),
                    target_name: message.target_name.clone(),
                    target_key: message.target_key.clone(),
                    payload: message.payload.clone(),
                    delivered: false,
                };
                if let Some(existing) = origin.actor_messages.get(&message.message_id) {
                    if existing.target_name != intent.target_name
                        || existing.target_key != intent.target_key
                        || existing.payload.data != intent.payload.data
                    {
                        return conflict(corr_id, "message_conflict");
                    }
                }
            }
            // Validate and compare every intent before changing origin state so a
            // later conflict cannot leave an earlier intent partially committed.
            for message in messages {
                origin
                    .actor_messages
                    .entry(message.message_id.clone())
                    .or_insert_with(|| ActorMessageIntent {
                        message_id: message.message_id.clone(),
                        source_name: name.clone(),
                        source_key: key.clone(),
                        target_name: message.target_name.clone(),
                        target_key: message.target_key.clone(),
                        payload: message.payload.clone(),
                        delivered: false,
                    });
            }
            match action {
                Action::Checkpoint { progress, .. } => {
                    let Some(next) = checkpoint_index.checked_add(1) else {
                        return conflict(corr_id, "checkpoint_exhausted");
                    };
                    entry.progress = Some(progress);
                    entry.checkpoint_index = next;
                }
                Action::Complete { result, .. } => {
                    entry.result = Some(result);
                    entry.task.state = "succeeded".into();
                }
                _ => unreachable!(),
            }
            object.version += 1;
            object.state = state.clone();
        }
        Action::Submit { .. } | Action::Claim { .. } => unreachable!(),
    }
    if !was_terminal && entry.terminal() {
        entry.task.timeout_at = None;
        entry.task.pid = None;
        entry.task.ttl = None;
        inbox.pending.retain(|pending| pending != &id);
    }
    entry.reply(corr_id, &name, &key, false, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(id: &str) -> ActorMessageIntent {
        ActorMessageIntent {
            message_id: id.to_owned(),
            source_name: "sender".to_owned(),
            source_key: "a".to_owned(),
            target_name: "receiver".to_owned(),
            target_key: "b".to_owned(),
            payload: Value {
                data: Some("eyJvayI6dHJ1ZX0".to_owned()),
                headers: None,
            },
            delivered: false,
        }
    }

    #[test]
    fn delivery_accepts_a_recipient_invocation_once_and_survives_reload() {
        let mut origin = OriginState::new("origin");
        origin.actor_messages.insert("m1".to_owned(), intent("m1"));

        assert_eq!(dispatch_messages(&mut origin, 42), 1);
        let inbox = &origin.actor_inboxes["receiver"]["b"];
        assert_eq!(inbox.last_sequence, 1);
        assert_eq!(inbox.pending, VecDeque::from(["m1".to_owned()]));
        assert_eq!(inbox.records["m1"].method, MESSAGE_METHOD);
        assert_eq!(inbox.records["m1"].accepted_at, 42);
        assert!(origin.actor_messages["m1"].delivered);

        let encoded = serde_json::to_vec(&origin).expect("state serializes");
        let mut restored: OriginState = serde_json::from_slice(&encoded).expect("state reloads");
        assert_eq!(dispatch_messages(&mut restored, 43), 0);
        assert_eq!(restored.actor_inboxes["receiver"]["b"].last_sequence, 1);
        assert_eq!(restored.actor_inboxes["receiver"]["b"].pending.len(), 1);
    }

    #[test]
    fn conflicting_recipient_invocation_is_left_for_operator_reconciliation() {
        let mut origin = OriginState::new("origin");
        origin.actor_messages.insert("m1".to_owned(), intent("m1"));
        let inbox = origin
            .actor_inboxes
            .entry("receiver".to_owned())
            .or_default()
            .entry("b".to_owned())
            .or_default();
        inbox.last_sequence = 1;
        inbox.pending.push_back("m1".to_owned());
        inbox.records.insert(
            "m1".to_owned(),
            Invocation {
                sequence: 1,
                accepted_at: 1,
                method: "other".to_owned(),
                input: Value {
                    data: Some("different".to_owned()),
                    headers: None,
                },
                max_attempts: 3,
                task: StoredTask::pending("m1".to_owned(), None),
                checkpoint_index: 0,
                progress: None,
                result: None,
                wait_id: None,
                steering: None,
                resume_value: None,
            },
        );

        assert_eq!(dispatch_messages(&mut origin, 2), 0);
        assert!(!origin.actor_messages["m1"].delivered);
    }
}
