//! A durable invocation keeps its place across worker attempts. Actor tasks
//! live in a separate namespace so workflow APIs cannot acquire or settle them.
use crate::objects::{incompatible_actor, protected, protection_conflict};
use crate::protocol::{new_corr_id, response, Value, MAX_OBJECT_VERSION};
use crate::store::{ActorMessageIntent, OriginState, StoredTask};
use crate::tasks::{acquire_task, mark_pending};
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue};
use std::collections::{HashMap, VecDeque};

mod children;
mod inspection;
mod steering;

use children::Address;
use steering::Steering;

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
    Inspect {
        after_sequence: Option<u32>,
        limit: Option<u32>,
    },
    WaitChild {
        turn_token: String,
        target_name: String,
        target_key: String,
        child_invocation_id: String,
    },
    EnqueueInstruction {
        turn_token: Option<String>,
        instruction_id: String,
        instruction: Value,
    },
    ReadSteering {
        turn_token: String,
    },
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
        ack_steering_through: Option<u32>,
        state: Value,
        progress: Value,
        #[serde(default)]
        messages: Vec<ActorMessage>,
    },
    Complete {
        turn_token: String,
        checkpoint_index: u32,
        ack_steering_through: Option<u32>,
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

fn normalize_payload(mut value: Value) -> Value {
    value.headers = value.headers.filter(|headers| !headers.is_empty());
    value
}

fn payload_matches(left: &Value, right: &Value) -> bool {
    left.data == right.data
        && left.headers.as_ref().filter(|headers| !headers.is_empty())
            == right.headers.as_ref().filter(|headers| !headers.is_empty())
}

fn intent_matches(left: &ActorMessageIntent, right: &ActorMessageIntent) -> bool {
    left.source_name == right.source_name
        && left.source_key == right.source_key
        && left.target_name == right.target_name
        && left.target_key == right.target_key
        && payload_matches(&left.payload, &right.payload)
}

// Check the actual recipient before mutating the sender. Replaying an
// already delivered message does not reserve the recipient key again.
enum Recipient {
    Existing,
    New { protected: bool },
}

fn check_recipient(
    origin: &mut OriginState,
    id: &str,
    name: &str,
    key: &str,
    payload: &Value,
    now: i64,
) -> Result<Recipient, &'static str> {
    if let Some(existing) = origin
        .actor_inboxes
        .get(name)
        .and_then(|keys| keys.get(key))
        .and_then(|inbox| inbox.records.get(id))
    {
        if existing.method != MESSAGE_METHOD || !payload_matches(&existing.input, payload) {
            return Err("recipient_conflict");
        }
        return Ok(Recipient::Existing);
    }
    barrier(origin, name, key, now);
    let protected = protected(payload);
    if incompatible_actor(origin, name, key, protected, now) {
        return Err("state_protection_conflict");
    }
    Ok(Recipient::New { protected })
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
        if let Action::Inspect { limit, .. } = &self.action {
            return self.key.as_deref().is_some_and(identifier)
                && self.invocation_id.is_none()
                && (1..=100).contains(&limit.unwrap_or(50));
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
            Action::WaitChild {
                turn_token,
                target_name,
                target_key,
                child_invocation_id,
            } => {
                identifier(turn_token)
                    && identifier(target_name)
                    && identifier(target_key)
                    && identifier(child_invocation_id)
            }
            Action::ReadSteering { turn_token } => identifier(turn_token),
            Action::EnqueueInstruction {
                turn_token,
                instruction_id,
                instruction,
            } => {
                turn_token.as_deref().is_none_or(identifier)
                    && identifier(instruction_id)
                    && payload(instruction)
            }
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
            Action::Claim { .. } | Action::Inspect { .. } => unreachable!(),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    child: Option<Address>,
    #[serde(default, skip_serializing_if = "Steering::unused")]
    instructions: Steering,
    #[serde(default, skip_serializing_if = "is_zero")]
    lease_expirations: u32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl Inbox {
    pub fn open_calls(&self) -> usize {
        self.records
            .values()
            .filter(|entry| !entry.terminal())
            .count()
    }
}

impl Invocation {
    // Unlike mark_pending, releasing a lease for a wait or continuation does
    // not end the current attempt.
    fn release(&mut self, state: &str) {
        self.task.state = state.to_owned();
        self.task.timeout_at = None;
        self.task.ttl = None;
        self.task.pid = None;
    }

    fn end_attempt(&mut self, retry: bool) {
        self.task.timeout_at = None;
        mark_pending(&mut self.task);
        if !retry || self.task.attempt.unwrap_or(0) >= self.max_attempts.into() {
            self.task.state = "failed".into();
            self.resume_value = None;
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

    fn record(&self, name: &str, key: &str) -> serde_json::Value {
        let mut record = self.metadata();
        record["name"] = json!(name);
        record["key"] = json!(key);
        record["input"] = json!(self.input);
        if let Some(progress) = &self.progress {
            record["progress"] = json!(progress);
        }
        if let Some(result) = &self.result {
            record["result"] = json!(result);
        }
        if let Some(steering) = &self.steering {
            record["steering"] = json!(steering);
        }
        record
    }

    fn reply(
        &self,
        corr_id: &str,
        name: &str,
        key: &str,
        grant: bool,
        state: Option<&Value>,
    ) -> Vec<u8> {
        let mut record = self.record(name, key);
        if grant {
            record["turnToken"] = json!(self.task.pid);
            if let Some(state) = state {
                record["state"] = json!(state);
            }
            if let Some(value) = &self.resume_value {
                record["resumeValue"] = json!(value);
            }
        }
        response(KIND, corr_id, 200, record)
    }
}

impl Inbox {
    pub(crate) fn pending_protection(&self) -> Option<bool> {
        self.head().map(|h| protected(&h.input))
    }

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
        // A suspended invocation holds its FIFO position without a worker
        // lease until its child settles, a matching resume or cancellation.
        if head.task.state == "acquired"
            && head.task.timeout_at.is_some_and(|deadline| deadline <= now)
        {
            head.lease_expirations += 1;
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
        // An earlier writer may have retained an undelivered intent. Leave
        // incompatible work for reconciliation instead of wedging the FIFO.
        match check_recipient(
            origin,
            &intent.message_id,
            &intent.target_name,
            &intent.target_key,
            &intent.payload,
            now,
        ) {
            Err(_) => continue,
            Ok(Recipient::Existing) => {
                if let Some(stored) = origin.actor_messages.get_mut(&intent.message_id) {
                    stored.delivered = true;
                    delivered += 1;
                }
                continue;
            }
            Ok(Recipient::New { .. }) => {}
        }
        let inbox = origin
            .actor_inboxes
            .entry(intent.target_name.clone())
            .or_default()
            .entry(intent.target_key.clone())
            .or_default();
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
                child: None,
                instructions: Steering::default(),
                lease_expirations: 0,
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
    head.instructions.begin_lease();
    head.task.timeout_at = Some(now.saturating_add(lease_ms.into()));
    let state = origin
        .objects
        .get(name)
        .and_then(|objects| objects.get(&key))
        .map(|o| &o.state);
    let reply = head.reply(corr_id, name, &key, true, state);
    head.steering = None;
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
    children::refresh(origin, &name, key.as_deref(), now);
    if let Action::Claim { method, lease_ms } = action {
        return claim(origin, corr_id, &name, &method, lease_ms, now);
    }
    let key = key.expect("validated key");
    if let Action::Inspect {
        after_sequence,
        limit,
    } = action
    {
        return inspection::inspect(
            origin,
            corr_id,
            &name,
            &key,
            after_sequence.unwrap_or(0),
            limit.unwrap_or(50) as usize,
            now,
        );
    }
    let id = invocation_id.expect("validated invocation id");
    if let Action::WaitChild {
        turn_token,
        target_name,
        target_key,
        child_invocation_id,
    } = action
    {
        return children::wait(
            origin,
            corr_id,
            now,
            Address {
                name,
                key,
                invocation_id: id,
            },
            &turn_token,
            Address {
                name: target_name,
                key: target_key,
                invocation_id: child_invocation_id,
            },
        );
    }
    let missing = || response(KIND, corr_id, 404, "invocation not found");
    if let Action::Submit {
        method,
        mut input,
        max_attempts,
    } = action
    {
        input = normalize_payload(input);
        if let Some(intent) = origin.actor_messages.get(&id) {
            let matches_recipient = intent.target_name == name
                && intent.target_key == key
                && method == MESSAGE_METHOD
                && payload_matches(&intent.payload, &input);
            if !matches_recipient {
                return conflict(corr_id, "recipient_conflict");
            }
        }
        let max_attempts = max_attempts.unwrap_or(3);
        if let Some(inbox) = origin
            .actor_inboxes
            .get_mut(&name)
            .and_then(|keys| keys.get_mut(&key))
        {
            inbox.expire(now);
            if let Some(old) = inbox.records.get(&id) {
                if old.method != method
                    || !payload_matches(&old.input, &input)
                    || old.max_attempts != max_attempts
                {
                    return conflict(corr_id, "invocation_conflict");
                }
                return old.reply(corr_id, &name, &key, false, None);
            }
        }
        if incompatible_actor(origin, &name, &key, protected(&input), now) {
            return protection_conflict(KIND, corr_id);
        }
        let inbox = origin
            .actor_inboxes
            .entry(name.clone())
            .or_default()
            .entry(key.clone())
            .or_default();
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
            child: None,
            instructions: Steering::default(),
            lease_expirations: 0,
        });
        return entry.reply(corr_id, &name, &key, false, None);
    }
    // Recipient collisions must be rejected before borrowing the sender inbox
    // and before any sender state can be acknowledged.
    match &action {
        Action::Send {
            message_id,
            target_name,
            target_key,
            payload,
            ..
        } => {
            if let Err(code) =
                check_recipient(origin, message_id, target_name, target_key, payload, now)
            {
                return conflict(corr_id, code);
            }
        }
        Action::Checkpoint { messages, .. } | Action::Complete { messages, .. } => {
            let mut formats = HashMap::new();
            for message in messages {
                if !message_valid(message) {
                    return response(KIND, corr_id, 400, "invalid actor message");
                }
                let target = (&message.target_name, &message.target_key);
                let sealed = match check_recipient(
                    origin,
                    &message.message_id,
                    target.0,
                    target.1,
                    &message.payload,
                    now,
                ) {
                    Err(code) => return conflict(corr_id, code),
                    Ok(Recipient::Existing) => continue,
                    Ok(Recipient::New { protected }) => protected,
                };
                if formats
                    .insert(target, sealed)
                    .is_some_and(|old| old != sealed)
                {
                    return protection_conflict(KIND, corr_id);
                }
            }
        }
        _ => {}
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
                entry.child = None;
                entry.wait_id = None;
                entry.resume_value = None;
            }
        }
        Action::Suspend {
            turn_token,
            wait_id,
        } => {
            let owned = turn_token.is_some();
            if turn_token
                .as_deref()
                .is_some_and(|token| !entry.owns(token))
                || (turn_token.is_none() && entry.task.state != "pending")
            {
                return conflict(corr_id, "turn_lost");
            }
            entry.release("suspended");
            entry.wait_id = Some(wait_id);
            if owned {
                entry.resume_value = None;
            }
        }
        Action::Resume { wait_id, value } => {
            if entry.task.state != "suspended" || wait_id.is_none() || entry.wait_id != wait_id {
                return conflict(corr_id, "not_suspended");
            }
            if entry.resume_value.is_some() && value.is_some() {
                return conflict(corr_id, "resume_pending");
            }
            entry.release("pending");
            entry.wait_id = None;
            if value.is_some() {
                entry.resume_value = value;
            }
        }
        Action::EnqueueInstruction {
            turn_token,
            instruction_id,
            instruction,
        } => {
            if turn_token
                .as_deref()
                .is_some_and(|token| !entry.owns(token))
            {
                return conflict(corr_id, "turn_lost");
            }
            if let Err(code) =
                entry
                    .instructions
                    .enqueue(instruction_id, instruction, entry.terminal())
            {
                return conflict(corr_id, code);
            }
        }
        Action::ReadSteering { turn_token } => {
            if !entry.owns(&turn_token) {
                return conflict(corr_id, "turn_lost");
            }
            let mut record = entry.record(&name, &key);
            record["instructions"] = json!(entry.instructions.read());
            return response(KIND, corr_id, 200, record);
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
                payload: normalize_payload(payload),
                delivered: false,
            };
            if let Some(existing) = origin.actor_messages.get(&message_id) {
                if !intent_matches(existing, &intent) {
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
            entry.resume_value = None;
            entry.end_attempt(retryable);
        }
        Action::Checkpoint {
            ref turn_token,
            checkpoint_index,
            ack_steering_through,
            ref state,
            ref messages,
            ..
        }
        | Action::Complete {
            ref turn_token,
            checkpoint_index,
            ack_steering_through,
            ref state,
            ref messages,
            ..
        } => {
            if !entry.owns(turn_token) || checkpoint_index != entry.checkpoint_index {
                return conflict(corr_id, "turn_lost");
            }
            if protected(state) != protected(&entry.input)
                || origin
                    .objects
                    .get(&name)
                    .and_then(|keys| keys.get(&key))
                    .is_some_and(|o| protected(&o.state) != protected(state))
            {
                return protection_conflict(KIND, corr_id);
            }
            let Some(prefix) = entry.instructions.prefix(ack_steering_through) else {
                return conflict(corr_id, "invalid_ack");
            };
            if matches!(action, Action::Complete { .. }) && prefix < entry.instructions.pending() {
                if ack_steering_through.is_none() {
                    return conflict(corr_id, "steering_pending");
                }
                // A new instruction raced the final read. Retry from the last
                // checkpoint with the entire uncommitted prefix still intact.
                entry.release("pending");
                return entry.reply(corr_id, &name, &key, false, None);
            }
            let intents: Vec<ActorMessageIntent> = messages
                .iter()
                .map(|message| ActorMessageIntent {
                    message_id: message.message_id.clone(),
                    source_name: name.clone(),
                    source_key: key.clone(),
                    target_name: message.target_name.clone(),
                    target_key: message.target_key.clone(),
                    payload: normalize_payload(message.payload.clone()),
                    delivered: false,
                })
                .collect();
            for (index, intent) in intents.iter().enumerate() {
                if intents[..index].iter().any(|previous| {
                    intent.message_id == previous.message_id && !intent_matches(intent, previous)
                }) {
                    return conflict(corr_id, "message_conflict");
                }
                if let Some(existing) = origin.actor_messages.get(&intent.message_id) {
                    if !intent_matches(existing, intent) {
                        return conflict(corr_id, "message_conflict");
                    }
                }
            }
            let next_checkpoint = if let Action::Checkpoint {
                checkpoint_index, ..
            } = &action
            {
                let Some(next) = checkpoint_index.checked_add(1) else {
                    return conflict(corr_id, "checkpoint_exhausted");
                };
                Some(next)
            } else {
                None
            };
            let object = origin
                .objects
                .entry(name.clone())
                .or_default()
                .entry(key.clone())
                .or_default();
            if object.version >= MAX_OBJECT_VERSION {
                return conflict(corr_id, "version_exhausted");
            }
            entry.resume_value = None;
            entry.instructions.acknowledge(prefix);
            // Insert only after every validation and collision check succeeds.
            for intent in intents {
                origin
                    .actor_messages
                    .entry(intent.message_id.clone())
                    .or_insert(intent);
            }
            match action {
                Action::Checkpoint { progress, .. } => {
                    entry.progress = Some(progress);
                    entry.checkpoint_index = next_checkpoint.expect("checkpoint has next index");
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
        Action::Submit { .. }
        | Action::Claim { .. }
        | Action::Inspect { .. }
        | Action::WaitChild { .. } => unreachable!(),
    }
    let settled = !was_terminal && entry.terminal();
    if settled {
        entry.task.timeout_at = None;
        entry.task.pid = None;
        entry.task.ttl = None;
        inbox.pending.retain(|pending| pending != &id);
    }
    let reply = entry.reply(corr_id, &name, &key, false, None);
    if settled {
        children::settled(origin, &name, &key, &id);
    }
    reply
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
                child: None,
                instructions: Steering::default(),
                lease_expirations: 0,
            },
        );

        assert_eq!(dispatch_messages(&mut origin, 2), 0);
        assert!(!origin.actor_messages["m1"].delivered);
    }

    fn invoke(origin: &mut OriginState, request: serde_json::Value, now: i64) -> serde_json::Value {
        let raw = RawValue::from_string(serde_json::to_string(&request).expect("request json"))
            .expect("raw request");
        let bytes = handle(origin, "test-correlation", &raw, now);
        let response: serde_json::Value = serde_json::from_slice(&bytes).expect("response json");
        response["data"].clone()
    }

    fn submit(id: &str) -> serde_json::Value {
        json!({
            "name":"accounts", "key":"alice", "invocationId":id,
            "action":"submit", "method":"add", "input":{"data":"Mw"}
        })
    }

    fn claim() -> serde_json::Value {
        json!({"name":"accounts", "action":"claim", "method":"add", "leaseMs":1000})
    }

    fn action(id: &str, name: &str) -> serde_json::Value {
        json!({"name":"accounts", "key":"alice", "invocationId":id, "action":name})
    }

    #[test]
    fn resume_continues_the_attempt_and_keeps_the_value_for_reclaim() {
        let mut origin = OriginState::new("origin");
        invoke(&mut origin, submit("a"), 0);
        let grant = invoke(&mut origin, claim(), 1);
        let mut suspend = action("a", "suspend");
        suspend["turnToken"] = grant["turnToken"].clone();
        suspend["waitId"] = json!("approval-1");
        assert_eq!(invoke(&mut origin, suspend, 2)["status"], "suspended");
        let mut resume = action("a", "resume");
        resume["waitId"] = json!("approval-1");
        resume["value"] = json!({"data":"b2s"});
        assert_eq!(invoke(&mut origin, resume, 3)["status"], "queued");
        let first = invoke(&mut origin, claim(), 4);
        assert_eq!(first["attempt"], 1);
        assert_eq!(first["resumeValue"], json!({"data":"b2s"}));
        let replacement = invoke(&mut origin, claim(), 1005);
        assert_eq!(replacement["attempt"], 2);
        assert_eq!(replacement["resumeValue"], json!({"data":"b2s"}));
    }

    #[test]
    fn an_unclaimed_resume_value_survives_external_repark_until_checkpoint() {
        let mut origin = OriginState::new("origin");
        invoke(&mut origin, submit("a"), 0);
        let grant = invoke(&mut origin, claim(), 1);
        let mut suspend = action("a", "suspend");
        suspend["turnToken"] = grant["turnToken"].clone();
        suspend["waitId"] = json!("approval-1");
        assert_eq!(invoke(&mut origin, suspend, 2)["status"], "suspended");

        let mut resume = action("a", "resume");
        resume["waitId"] = json!("approval-1");
        resume["value"] = json!({"data":"b2s"});
        assert_eq!(invoke(&mut origin, resume, 3)["status"], "queued");

        let mut external_suspend = action("a", "suspend");
        external_suspend["waitId"] = json!("approval-2");
        assert_eq!(
            invoke(&mut origin, external_suspend, 4)["status"],
            "suspended"
        );
        let mut external_resume = action("a", "resume");
        external_resume["waitId"] = json!("approval-2");
        assert_eq!(invoke(&mut origin, external_resume, 5)["status"], "queued");

        let replacement = invoke(&mut origin, claim(), 6);
        assert_eq!(replacement["resumeValue"], json!({"data":"b2s"}));
        let mut checkpoint = action("a", "checkpoint");
        checkpoint["turnToken"] = replacement["turnToken"].clone();
        checkpoint["checkpointIndex"] = replacement["checkpointIndex"].clone();
        checkpoint["state"] = json!({"data":"Mw"});
        checkpoint["progress"] = json!({"data":"Mw"});
        assert_eq!(invoke(&mut origin, checkpoint, 7)["status"], "running");
        let reclaimed = invoke(&mut origin, claim(), 1007);
        assert!(reclaimed.get("resumeValue").is_none());
    }

    #[test]
    fn cancellation_releases_a_suspended_head_and_invalidates_its_wait() {
        let mut origin = OriginState::new("origin");
        invoke(&mut origin, submit("a"), 0);
        invoke(&mut origin, submit("b"), 1);
        let mut suspend = action("a", "suspend");
        suspend["waitId"] = json!("approval-1");
        assert_eq!(invoke(&mut origin, suspend, 2)["status"], "suspended");
        assert_eq!(invoke(&mut origin, claim(), 300_003)["status"], "idle");
        let cancelled = invoke(&mut origin, action("a", "cancel"), 300_004);
        assert_eq!(cancelled["status"], "cancelled");
        assert!(cancelled.get("waitId").is_none());
        let mut resume = action("a", "resume");
        resume["waitId"] = json!("approval-1");
        assert_eq!(
            invoke(&mut origin, resume, 300_005)["code"],
            "not_suspended"
        );
        assert_eq!(invoke(&mut origin, claim(), 300_006)["invocationId"], "b");
    }

    #[test]
    fn message_headers_and_batch_duplicates_are_fenced_before_commit() {
        let mut origin = OriginState::new("origin");
        invoke(&mut origin, submit("a"), 0);
        let grant = invoke(&mut origin, claim(), 1);
        let mut checkpoint = action("a", "checkpoint");
        checkpoint["turnToken"] = grant["turnToken"].clone();
        checkpoint["checkpointIndex"] = json!(0);
        checkpoint["state"] = json!({"data":"Mw"});
        checkpoint["progress"] = json!({"data":"Mw"});
        checkpoint["messages"] = json!([
            {"messageId":"m1", "targetName":"sink", "targetKey":"k", "payload":{"data":"b2s", "headers":{"x":"1"}}},
            {"messageId":"m1", "targetName":"other", "targetKey":"k", "payload":{"data":"b2s", "headers":{"x":"1"}}}
        ]);
        let duplicate = invoke(&mut origin, checkpoint, 2);
        assert_eq!(duplicate["code"], "message_conflict");
        assert!(origin.objects.is_empty());

        let mut first = action("a", "checkpoint");
        first["turnToken"] = grant["turnToken"].clone();
        first["checkpointIndex"] = json!(0);
        first["state"] = json!({"data":"Mw"});
        first["progress"] = json!({"data":"Mw"});
        first["messages"] = json!([
            {"messageId":"m1", "targetName":"sink", "targetKey":"k", "payload":{"data":"b2s", "headers":{"x":"1"}}}
        ]);
        assert_eq!(invoke(&mut origin, first, 3)["status"], "running");
        let mut send = action("a", "send");
        send["turnToken"] = grant["turnToken"].clone();
        send["messageId"] = json!("m1");
        send["targetName"] = json!("sink");
        send["targetKey"] = json!("k");
        send["payload"] = json!({"data":"b2s", "headers":{"x":"2"}});
        assert_eq!(invoke(&mut origin, send, 4)["code"], "message_conflict");
    }

    #[test]
    fn checkpoint_overflow_does_not_insert_messages_or_objects() {
        let mut origin = OriginState::new("origin");
        invoke(&mut origin, submit("a"), 0);
        let grant = invoke(&mut origin, claim(), 1);
        origin
            .actor_inboxes
            .get_mut("accounts")
            .and_then(|keys| keys.get_mut("alice"))
            .and_then(|inbox| inbox.records.get_mut("a"))
            .expect("submitted invocation")
            .checkpoint_index = u32::MAX;
        let mut checkpoint = action("a", "checkpoint");
        checkpoint["turnToken"] = grant["turnToken"].clone();
        checkpoint["checkpointIndex"] = json!(u32::MAX);
        checkpoint["state"] = json!({"data":"Mw"});
        checkpoint["progress"] = json!({"data":"Mw"});
        checkpoint["messages"] = json!([
            {"messageId":"m1", "targetName":"sink", "targetKey":"k", "payload":{"data":"b2s"}}
        ]);

        assert_eq!(
            invoke(&mut origin, checkpoint, 2)["code"],
            "checkpoint_exhausted"
        );
        assert!(origin.objects.is_empty());
        assert!(origin.actor_messages.is_empty());
        assert_eq!(
            origin.actor_inboxes["accounts"]["alice"].records["a"].checkpoint_index,
            u32::MAX
        );
    }

    #[test]
    fn recipient_collision_is_rejected_before_sender_completion() {
        let mut origin = OriginState::new("origin");
        invoke(&mut origin, submit("a"), 0);
        let grant = invoke(&mut origin, claim(), 1);
        let inbox = origin
            .actor_inboxes
            .entry("sink".to_owned())
            .or_default()
            .entry("k".to_owned())
            .or_default();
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
                child: None,
                instructions: Steering::default(),
                lease_expirations: 0,
            },
        );
        let mut complete = action("a", "complete");
        complete["turnToken"] = grant["turnToken"].clone();
        complete["checkpointIndex"] = json!(0);
        complete["state"] = json!({"data":"Mw"});
        complete["result"] = json!({"data":"Mw"});
        complete["messages"] = json!([
            {"messageId":"m1", "targetName":"sink", "targetKey":"k", "payload":{"data":"b2s"}}
        ]);
        assert_eq!(
            invoke(&mut origin, complete, 2)["code"],
            "recipient_conflict"
        );
        assert_eq!(
            origin.actor_inboxes["accounts"]["alice"].records["a"]
                .task
                .state,
            "acquired"
        );
        assert!(origin.objects.is_empty());
    }
}
