//! Engine-native durable signal inbox.
//!
//! A logical inbox is scoped to one origin and survives workflow generations.
//! Sends are deduplicated by `(inbox, signal, messageId)` and receive a
//! per-signal sequence in the committing state write. Receives consume through
//! a logical cursor that is independent of generation, so an accepted but
//! unconsumed message carries across rollover exactly once.

use sha2::{Digest, Sha256};

use crate::protocol::{
    RequestHead, SignalBindData, SignalCloseData, SignalDelivery, SignalReceipt, SignalReceiptData,
    SignalReceiveData, SignalSendData, Value, MAX_TIMESTAMP_MS, SIGNAL_CONFLICT_CODE,
    SIGNAL_EXPIRED_CODE, SIGNAL_GENERATION_CLOSED_CODE, SIGNAL_INBOX_FULL_CODE,
    SIGNAL_WORKFLOW_FINISHED_CODE,
};
use crate::store::{
    OriginState, SignalInbox, SignalWaiter, StoredSignalDedupe, StoredSignalMessage,
    MAX_SIGNAL_INBOX_CAPACITY,
};
use crate::tasks::{purge_task_timeout, schedule_pending_offer};

pub fn message_key(signal: &str, message_id: &str) -> String {
    format!("{signal}\u{0}{message_id}")
}

pub fn assignment_key(generation: u64, signal: &str, cursor: u64) -> String {
    format!("{generation}\u{0}{signal}\u{0}{cursor}")
}

/// Hashes the payload with a canonical encoding. Header order is sorted so a
/// retry that builds the same map in another order still matches.
pub(crate) fn payload_hash(payload: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"signal-payload-v1\0");
    match &payload.headers {
        Some(headers) => {
            hasher.update([1]);
            let mut entries: Vec<_> = headers.iter().collect();
            entries.sort_unstable_by_key(|(key, _)| *key);
            hasher.update((entries.len() as u64).to_le_bytes());
            for (key, value) in entries {
                hasher.update((key.len() as u64).to_le_bytes());
                hasher.update(key.as_bytes());
                hasher.update((value.len() as u64).to_le_bytes());
                hasher.update(value.as_bytes());
            }
        }
        None => hasher.update([0]),
    }
    match &payload.data {
        Some(data) => {
            hasher.update([1]);
            hasher.update((data.len() as u64).to_le_bytes());
            hasher.update(data.as_bytes());
        }
        None => hasher.update([0]),
    }
    format!("{:x}", hasher.finalize())
}

fn receipt_from_dedupe(inbox: &SignalInbox, dedupe: &StoredSignalDedupe) -> SignalReceipt {
    SignalReceipt {
        inbox: inbox.id.clone(),
        signal: dedupe.signal.clone(),
        message_id: dedupe.message_id.clone(),
        sequence: dedupe.sequence,
        state: dedupe.state.clone(),
        payload_hash: dedupe.payload_hash.clone(),
        timeout_at: dedupe.timeout_at,
        accepted_at: dedupe.accepted_at,
        delivered_at: dedupe.delivered_at,
        delivery_count: dedupe.delivery_count,
        generation: dedupe.generation,
    }
}

fn projected_receipt_from_dedupe(
    inbox: &SignalInbox,
    dedupe: &StoredSignalDedupe,
    now: i64,
) -> SignalReceipt {
    let mut receipt = receipt_from_dedupe(inbox, dedupe);
    if receipt.state == "accepted" && receipt.timeout_at.is_some_and(|at| at <= now) {
        receipt.state = "expired".to_owned();
    }
    receipt
}

fn delivery_from_message(inbox: &SignalInbox, message: &StoredSignalMessage) -> SignalDelivery {
    SignalDelivery {
        receipt: SignalReceipt {
            inbox: inbox.id.clone(),
            signal: message.signal.clone(),
            message_id: message.message_id.clone(),
            sequence: message.sequence,
            state: message.state.clone(),
            payload_hash: message.payload_hash.clone(),
            timeout_at: message.timeout_at,
            accepted_at: message.accepted_at,
            delivered_at: message.delivered_at,
            delivery_count: message.delivery_count,
            generation: message.generation,
        },
        payload: message.payload.clone(),
    }
}

fn valid_capacity(value: usize) -> bool {
    (1..=MAX_SIGNAL_INBOX_CAPACITY).contains(&value)
}

fn expire_due_messages(inbox: &mut SignalInbox, now: i64) {
    let mut expired: Vec<String> = Vec::new();
    for (key, message) in inbox.messages.iter_mut() {
        if message.state == "accepted" && message.timeout_at.is_some_and(|at| at <= now) {
            message.state = "expired".to_owned();
            expired.push(key.clone());
        }
    }
    for key in expired {
        let Some(message) = inbox.messages.get(&key) else {
            continue;
        };
        inbox.queued = inbox.queued.saturating_sub(1);
        if let Some(count) = inbox.queued_by_signal.get_mut(&message.signal) {
            *count = count.saturating_sub(1);
        }
        if let Some(dedupe) = inbox.dedupe.get_mut(&key) {
            dedupe.state = "expired".to_owned();
        }
    }
    for dedupe in inbox.dedupe.values_mut() {
        if dedupe.state == "accepted" && dedupe.timeout_at.is_some_and(|at| at <= now) {
            dedupe.state = "expired".to_owned();
        }
    }
}

/// Moves an inbox to terminal state and discards payloads while retaining the
/// compact dedupe receipt for the rest of the origin's retained life. Returns
/// the waiters that the caller must wake so they observe the terminal state.
pub fn mark_terminal(inbox: &mut SignalInbox) -> Vec<SignalWaiter> {
    if inbox.state == "terminal" {
        return Vec::new();
    }
    inbox.state = "terminal".to_owned();
    for message in inbox.messages.values() {
        let key = message_key(&message.signal, &message.message_id);
        if let Some(dedupe) = inbox.dedupe.get_mut(&key) {
            dedupe.state = message.state.clone();
            dedupe.delivered_at = message.delivered_at;
            dedupe.delivery_count = message.delivery_count;
            dedupe.timeout_at = message.timeout_at;
        }
    }
    inbox.messages.clear();
    inbox.message_index.clear();
    inbox.assignments.clear();
    inbox.queued = 0;
    inbox.queued_by_signal.clear();
    std::mem::take(&mut inbox.waiters)
}

fn wake_waiter_tasks(
    state: &mut OriginState,
    inbox_id: &str,
    waiters: Vec<SignalWaiter>,
    now: i64,
) {
    let retry_ttl = state.retry_ttl;
    for waiter in waiters {
        let Some(task) = state.tasks.get_mut(&waiter.task_id) else {
            continue;
        };
        if task.state != "suspended" {
            continue;
        }
        task.state = "pending".to_owned();
        task.resumes = vec![format!("signal:{inbox_id}:{}", waiter.signal)];
        task.timeout_at = Some(now.saturating_add(retry_ttl));
        schedule_pending_offer(state, &waiter.task_id, now);
    }
}

/// Projects expiry and logical-run terminal state before each dispatch. The
/// active generation's bound task is the run: when its root promise settles,
/// the logical inbox becomes terminal and compacts. Terminal inboxes are
/// skipped because their dedupe records are projected at read time.
pub fn refresh_inboxes(state: &mut OriginState, now: i64) {
    let ids: Vec<String> = state.inboxes.keys().cloned().collect();
    for id in ids {
        let Some(inbox) = state.inboxes.get_mut(&id) else {
            continue;
        };
        if inbox.state == "terminal" {
            continue;
        }
        expire_due_messages(inbox, now);
        let should_terminate = {
            let Some(inbox) = state.inboxes.get(&id) else {
                continue;
            };
            inbox.state == "open"
                && inbox.generation_task.as_ref().is_some_and(|task_id| {
                    state
                        .promises
                        .get(task_id)
                        .is_some_and(|promise| promise.is_settled())
                })
        };
        if should_terminate {
            let waiters = {
                let Some(inbox) = state.inboxes.get_mut(&id) else {
                    continue;
                };
                mark_terminal(inbox)
            };
            wake_waiter_tasks(state, &id, waiters, now);
        }
    }
}

fn wake_waiters(state: &mut OriginState, inbox_id: &str, signal: &str, now: i64) {
    let waiters = {
        let Some(inbox) = state.inboxes.get_mut(inbox_id) else {
            return;
        };
        let mut retained = Vec::new();
        let mut wake = Vec::new();
        for waiter in inbox.waiters.drain(..) {
            if waiter.signal == signal {
                wake.push(waiter);
            } else {
                retained.push(waiter);
            }
        }
        inbox.waiters = retained;
        wake
    };
    wake_waiter_tasks(state, inbox_id, waiters, now);
}

pub fn handle_signal_send(
    state: &mut OriginState,
    head: &RequestHead,
    data: &SignalSendData,
    now: i64,
) -> Vec<u8> {
    let kind = "signal.send";
    if data.timeout_at.is_some_and(|at| at < 0) || data.generation == Some(0) {
        return crate::protocol::response(kind, &head.corr_id, 400, "bad request");
    }
    if data
        .inbox_capacity
        .is_some_and(|capacity| !valid_capacity(capacity))
        || data
            .signal_capacity
            .is_some_and(|capacity| !valid_capacity(capacity))
    {
        return crate::protocol::response(kind, &head.corr_id, 400, "bad request");
    }

    let key = message_key(&data.signal, &data.message_id);
    let hash = payload_hash(&data.payload);

    if let Some(inbox) = state.inboxes.get(&data.inbox) {
        if let Some(dedupe) = inbox.dedupe.get(&key) {
            let receipt = projected_receipt_from_dedupe(inbox, dedupe, now);
            if dedupe.payload_hash == hash {
                return crate::protocol::response(
                    kind,
                    &head.corr_id,
                    200,
                    serde_json::json!({
                        "receipt": receipt,
                        "duplicate": true,
                        "activeGeneration": inbox.active_generation,
                    }),
                );
            }
            return crate::protocol::response(
                kind,
                &head.corr_id,
                409,
                serde_json::json!({
                    "code": SIGNAL_CONFLICT_CODE,
                    "message": "message id already accepted with a different payload",
                    "receipt": receipt,
                }),
            );
        }
    }

    if let Some(inbox) = state.inboxes.get(&data.inbox) {
        if inbox.state == "terminal" {
            return crate::protocol::response(
                kind,
                &head.corr_id,
                409,
                serde_json::json!({
                    "code": SIGNAL_WORKFLOW_FINISHED_CODE,
                    "message": "logical workflow is terminal",
                    "activeGeneration": inbox.active_generation,
                }),
            );
        }
        if let Some(generation) = data.generation {
            if inbox.active_generation != 0 && generation != inbox.active_generation {
                return crate::protocol::response(
                    kind,
                    &head.corr_id,
                    409,
                    serde_json::json!({
                        "code": SIGNAL_GENERATION_CLOSED_CODE,
                        "message": "generation is not active",
                        "activeGeneration": inbox.active_generation,
                    }),
                );
            }
        }
    }

    let timeout_at = data.timeout_at.map(|at| at.min(MAX_TIMESTAMP_MS));
    if timeout_at.is_some_and(|at| at <= now) {
        return crate::protocol::response(
            kind,
            &head.corr_id,
            410,
            serde_json::json!({
                "code": SIGNAL_EXPIRED_CODE,
                "message": "signal deadline has passed",
            }),
        );
    }

    let inbox = state
        .inboxes
        .entry(data.inbox.clone())
        .or_insert_with(|| SignalInbox::new(&data.inbox));
    if let Some(capacity) = data.inbox_capacity {
        if inbox.queued == 0 && inbox.dedupe.is_empty() {
            inbox.capacity = capacity;
        }
    }
    if let Some(capacity) = data.signal_capacity {
        if inbox.queued == 0 && inbox.dedupe.is_empty() {
            inbox.signal_capacity = capacity;
        }
    }
    if inbox.active_generation == 0 {
        if let Some(generation) = data.generation {
            inbox.active_generation = generation;
        }
    }

    let signal_queued = inbox
        .queued_by_signal
        .get(&data.signal)
        .copied()
        .unwrap_or(0);
    if inbox.queued >= inbox.capacity || signal_queued >= inbox.signal_capacity {
        return crate::protocol::response(
            kind,
            &head.corr_id,
            429,
            serde_json::json!({
                "code": SIGNAL_INBOX_FULL_CODE,
                "message": "signal inbox is full",
                "retryable": true,
                "activeGeneration": inbox.active_generation,
            }),
        );
    }

    let sequence = inbox.next_sequence.get(&data.signal).copied().unwrap_or(1);
    inbox
        .next_sequence
        .insert(data.signal.clone(), sequence.saturating_add(1));

    let generation = data.generation.unwrap_or(inbox.active_generation);
    let message = StoredSignalMessage {
        sequence,
        signal: data.signal.clone(),
        message_id: data.message_id.clone(),
        payload: data.payload.clone(),
        payload_hash: hash.clone(),
        state: "accepted".to_owned(),
        timeout_at,
        accepted_at: now,
        delivered_at: None,
        delivery_count: 0,
        generation,
    };
    let dedupe = StoredSignalDedupe {
        signal: data.signal.clone(),
        message_id: data.message_id.clone(),
        payload_hash: hash,
        sequence,
        state: "accepted".to_owned(),
        timeout_at,
        accepted_at: now,
        delivered_at: None,
        delivery_count: 0,
        generation,
    };
    inbox.messages.insert(key.clone(), message);
    inbox.dedupe.insert(key.clone(), dedupe.clone());
    inbox
        .message_index
        .entry(data.signal.clone())
        .or_default()
        .insert(sequence, key);
    inbox.queued = inbox.queued.saturating_add(1);
    *inbox
        .queued_by_signal
        .entry(data.signal.clone())
        .or_insert(0) += 1;
    let active_generation = inbox.active_generation;

    wake_waiters(state, &data.inbox, &data.signal, now);

    let receipt = receipt_from_dedupe(
        &state.inboxes[&data.inbox],
        &state.inboxes[&data.inbox].dedupe[&message_key(&data.signal, &data.message_id)],
    );
    crate::protocol::response(
        kind,
        &head.corr_id,
        200,
        serde_json::json!({
            "receipt": receipt,
            "duplicate": false,
            "activeGeneration": active_generation,
        }),
    )
}

pub fn handle_signal_receive(
    state: &mut OriginState,
    head: &RequestHead,
    data: &SignalReceiveData,
    now: i64,
) -> Vec<u8> {
    let kind = "signal.receive";
    if data.generation == Some(0)
        || (data.wait && (data.version.is_none() || data.task_id.is_none()))
    {
        return crate::protocol::response(kind, &head.corr_id, 400, "bad request");
    }

    if let Some(task_id) = data.task_id.as_deref() {
        let Some(task) = state.tasks.get(task_id) else {
            return crate::protocol::response(kind, &head.corr_id, 404, "task not found");
        };
        if data.wait {
            let version = data.version.unwrap_or(-1);
            if task.state != "acquired" || task.version != version {
                return crate::protocol::response(kind, &head.corr_id, 409, "conflict");
            }
        }
    }

    let mut dropped_waiters = Vec::new();
    let (generation, cursor) = {
        let inbox = state
            .inboxes
            .entry(data.inbox.clone())
            .or_insert_with(|| SignalInbox::new(&data.inbox));
        if inbox.state == "terminal" {
            return crate::protocol::response(
                kind,
                &head.corr_id,
                409,
                serde_json::json!({
                    "code": SIGNAL_WORKFLOW_FINISHED_CODE,
                    "message": "logical workflow is terminal",
                    "activeGeneration": inbox.active_generation,
                }),
            );
        }

        let current = inbox.active_generation;
        let generation = match data.generation {
            Some(generation) => generation,
            None if current == 0 => 1,
            None => current,
        };
        let cursor = data.cursor.unwrap_or(0);

        if current == 0 {
            inbox.active_generation = generation;
            if data.task_id.is_some() {
                inbox.generation_task = data.task_id.clone();
            }
        } else if generation > current {
            if data.task_id.is_none() {
                return crate::protocol::response(kind, &head.corr_id, 400, "bad request");
            }
            inbox.active_generation = generation;
            inbox.generation_task = data.task_id.clone();
            dropped_waiters = std::mem::take(&mut inbox.waiters);
        } else if generation < current {
            let key = assignment_key(generation, &data.signal, cursor);
            if !inbox.assignments.contains_key(&key) {
                return crate::protocol::response(
                    kind,
                    &head.corr_id,
                    409,
                    serde_json::json!({
                        "code": SIGNAL_GENERATION_CLOSED_CODE,
                        "message": "generation is not active",
                        "activeGeneration": current,
                    }),
                );
            }
        } else if inbox.generation_task.is_none() && data.task_id.is_some() {
            inbox.generation_task = data.task_id.clone();
        }

        (generation, cursor)
    };
    if !dropped_waiters.is_empty() {
        wake_waiter_tasks(state, &data.inbox, dropped_waiters, now);
    }
    let inbox = state
        .inboxes
        .get_mut(&data.inbox)
        .expect("inbox was created above");

    let assignment_key = assignment_key(generation, &data.signal, cursor);
    if let Some(message_key) = inbox.assignments.get(&assignment_key).cloned() {
        if let Some(message) = inbox.messages.get(&message_key) {
            let delivery = delivery_from_message(inbox, message);
            return crate::protocol::response(
                kind,
                &head.corr_id,
                200,
                serde_json::json!({
                    "message": delivery,
                    "waiting": false,
                    "replay": true,
                    "activeGeneration": inbox.active_generation,
                }),
            );
        }
        if let Some(dedupe) = inbox.dedupe.get(&message_key) {
            let receipt = receipt_from_dedupe(inbox, dedupe);
            return crate::protocol::response(
                kind,
                &head.corr_id,
                200,
                serde_json::json!({
                    "message": serde_json::Value::Null,
                    "receipt": receipt,
                    "compacted": true,
                    "replay": true,
                    "activeGeneration": inbox.active_generation,
                }),
            );
        }
        inbox.assignments.remove(&assignment_key);
    }

    let next = inbox.receive_cursor.get(&data.signal).copied().unwrap_or(1);
    let mut new_cursor = next;
    let mut found: Option<String> = None;
    if let Some(index) = inbox.message_index.get(&data.signal) {
        for (&sequence, message_key) in index.range(next..) {
            new_cursor = sequence.saturating_add(1);
            match inbox.messages.get(message_key) {
                Some(message) if message.state == "accepted" => {
                    found = Some(message_key.clone());
                    break;
                }
                _ => continue,
            }
        }
        inbox.receive_cursor.insert(data.signal.clone(), new_cursor);
    }

    if let Some(message_key) = found {
        let mut message = inbox.messages.get(&message_key).unwrap().clone();
        message.state = "delivered".to_owned();
        message.delivered_at = Some(now);
        message.delivery_count = message.delivery_count.saturating_add(1);
        let delivery_count = message.delivery_count;
        inbox.messages.insert(message_key.clone(), message.clone());
        let delivery = delivery_from_message(inbox, &message);
        if let Some(dedupe) = inbox.dedupe.get_mut(&message_key) {
            dedupe.state = "delivered".to_owned();
            dedupe.delivered_at = Some(now);
            dedupe.delivery_count = delivery_count;
        }
        inbox.assignments.insert(assignment_key, message_key);
        inbox.queued = inbox.queued.saturating_sub(1);
        if let Some(count) = inbox.queued_by_signal.get_mut(&data.signal) {
            *count = count.saturating_sub(1);
        }
        return crate::protocol::response(
            kind,
            &head.corr_id,
            200,
            serde_json::json!({
                "message": delivery,
                "waiting": false,
                "replay": false,
                "activeGeneration": inbox.active_generation,
            }),
        );
    }

    if data.wait {
        let task_id = data.task_id.clone().unwrap();
        let waiter = SignalWaiter {
            task_id: task_id.clone(),
            signal: data.signal.clone(),
            generation,
            cursor,
        };
        inbox
            .waiters
            .retain(|existing| !(existing.task_id == task_id && existing.signal == waiter.signal));
        inbox.waiters.push(waiter);
        let task = state.tasks.get_mut(&task_id).unwrap();
        task.state = "suspended".to_owned();
        task.ttl = None;
        task.pid = None;
        task.resumes.clear();
        task.parked = None;
        task.timeout_at = None;
        state.task_acquired_at.remove(&task_id);
        purge_task_timeout(state, &task_id);
        return crate::protocol::response(
            kind,
            &head.corr_id,
            200,
            serde_json::json!({
                "message": serde_json::Value::Null,
                "waiting": true,
                "replay": false,
                "activeGeneration": state.inboxes[&data.inbox].active_generation,
            }),
        );
    }

    crate::protocol::response(
        kind,
        &head.corr_id,
        200,
        serde_json::json!({
            "message": serde_json::Value::Null,
            "waiting": false,
            "replay": false,
            "activeGeneration": inbox.active_generation,
        }),
    )
}

pub fn handle_signal_receipt(
    state: &OriginState,
    head: &RequestHead,
    data: &SignalReceiptData,
    now: i64,
) -> Vec<u8> {
    let kind = "signal.receipt";
    let Some(inbox) = state.inboxes.get(&data.inbox) else {
        return crate::protocol::response(kind, &head.corr_id, 404, "not found");
    };
    let key = message_key(&data.signal, &data.message_id);
    let Some(dedupe) = inbox.dedupe.get(&key) else {
        return crate::protocol::response(kind, &head.corr_id, 404, "not found");
    };
    let receipt = projected_receipt_from_dedupe(inbox, dedupe, now);
    crate::protocol::response(
        kind,
        &head.corr_id,
        200,
        serde_json::json!({
            "receipt": receipt,
            "activeGeneration": inbox.active_generation,
        }),
    )
}

pub fn handle_signal_bind(
    state: &mut OriginState,
    head: &RequestHead,
    data: &SignalBindData,
    now: i64,
) -> Vec<u8> {
    let kind = "signal.bind";
    if data.generation == 0 || data.inbox.is_empty() || data.task_id.is_empty() {
        return crate::protocol::response(kind, &head.corr_id, 400, "bad request");
    }

    let mut dropped_waiters = Vec::new();
    let response = {
        let inbox = state
            .inboxes
            .entry(data.inbox.clone())
            .or_insert_with(|| SignalInbox::new(&data.inbox));
        if inbox.state == "terminal" {
            return crate::protocol::response(
                kind,
                &head.corr_id,
                409,
                serde_json::json!({
                    "code": SIGNAL_WORKFLOW_FINISHED_CODE,
                    "message": "logical workflow is terminal",
                    "activeGeneration": inbox.active_generation,
                }),
            );
        }
        let current = inbox.active_generation;
        if data.generation < current {
            return crate::protocol::response(
                kind,
                &head.corr_id,
                409,
                serde_json::json!({
                    "code": SIGNAL_GENERATION_CLOSED_CODE,
                    "message": "generation is not active",
                    "activeGeneration": current,
                }),
            );
        }
        if data.generation > current {
            inbox.active_generation = data.generation;
            inbox.generation_task = Some(data.task_id.clone());
            dropped_waiters = std::mem::take(&mut inbox.waiters);
        } else {
            match inbox.generation_task.as_deref() {
                None => inbox.generation_task = Some(data.task_id.clone()),
                Some(task_id) if task_id == data.task_id => {}
                Some(task_id) => {
                    return crate::protocol::response(
                        kind,
                        &head.corr_id,
                        409,
                        serde_json::json!({
                            "code": SIGNAL_CONFLICT_CODE,
                            "message": "generation is bound to a different task",
                            "activeGeneration": current,
                            "taskId": task_id,
                        }),
                    );
                }
            }
        }
        crate::protocol::response(
            kind,
            &head.corr_id,
            200,
            serde_json::json!({
                "inbox": data.inbox,
                "activeGeneration": inbox.active_generation,
                "taskId": data.task_id,
            }),
        )
    };
    if !dropped_waiters.is_empty() {
        wake_waiter_tasks(state, &data.inbox, dropped_waiters, now);
    }
    response
}

pub fn handle_signal_close(
    state: &mut OriginState,
    head: &RequestHead,
    data: &SignalCloseData,
    now: i64,
) -> Vec<u8> {
    let kind = "signal.close";
    let waiters = {
        let Some(inbox) = state.inboxes.get_mut(&data.inbox) else {
            return crate::protocol::response(kind, &head.corr_id, 404, "not found");
        };
        mark_terminal(inbox)
    };
    wake_waiter_tasks(state, &data.inbox, waiters, now);
    crate::protocol::response(
        kind,
        &head.corr_id,
        200,
        serde_json::json!({"inbox": data.inbox, "state": "terminal"}),
    )
}
