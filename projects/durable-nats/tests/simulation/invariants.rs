//! State projections and invariant checks used by the simulator.

use std::collections::{BTreeMap, HashMap};

use durable_nats::protocol::{
    Promise, RawRequest, TASK_TIMEOUT_TYPE_LEASE, TASK_TIMEOUT_TYPE_RETRY,
};
use durable_nats::store::{OriginState, StoredPromise};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub invariant: String,
    pub detail: String,
}

impl Violation {
    pub fn new(invariant: &str, detail: impl Into<String>) -> Self {
        Self {
            invariant: invariant.to_owned(),
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromiseSummary {
    pub id: String,
    pub state: String,
    pub value: Value,
    pub tags: BTreeMap<String, String>,
    pub timeout_at: i64,
    pub settled_at: Option<i64>,
}

impl PromiseSummary {
    pub fn from_stored(promise: &StoredPromise) -> Self {
        Self {
            id: promise.id.clone(),
            state: promise.state.clone(),
            value: serde_json::to_value(&promise.value).unwrap_or(Value::Null),
            tags: promise
                .tags
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            timeout_at: promise.timeout_at,
            settled_at: promise.settled_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRecord {
    pub state: String,
    pub value: Value,
    pub settled_at: Option<i64>,
}

impl TerminalRecord {
    pub fn of(promise: &StoredPromise) -> Self {
        Self {
            state: promise.state.clone(),
            value: serde_json::to_value(&promise.value).unwrap_or(Value::Null),
            settled_at: promise.settled_at,
        }
    }

    pub fn matches(&self, promise: &Promise) -> bool {
        self.state == promise.state
            && self.value == serde_json::to_value(&promise.value).unwrap_or(Value::Null)
            && self.settled_at == promise.settled_at
    }
}

pub type TerminalMap = HashMap<String, TerminalRecord>;

/// Records first observations of terminal promises and rejects any later
/// attempt to change them.
pub fn observe_terminal(state: &OriginState, seen: &mut TerminalMap) -> Result<(), Violation> {
    let mut ids: Vec<&String> = state.promises.keys().collect();
    ids.sort();
    for id in ids {
        let promise = &state.promises[id];
        match seen.get(id) {
            Some(record) if promise.is_pending() => {
                return Err(Violation::new(
                    "terminal_outcome",
                    format!("promise {id} returned to pending after {}", record.state),
                ));
            }
            Some(record) if !record.matches(&promise.to_promise()) => {
                return Err(Violation::new(
                    "terminal_outcome",
                    format!(
                        "promise {id} changed terminal outcome from {} to {}",
                        record.state, promise.state
                    ),
                ));
            }
            None if promise.is_settled() => {
                seen.insert(id.clone(), TerminalRecord::of(promise));
            }
            _ => {}
        }
    }
    Ok(())
}

/// A canonical durable-state projection. Outbox leases and random
/// correlation ids are deliberately excluded.
pub fn durable_view(state: &OriginState) -> String {
    let promises: BTreeMap<&String, PromiseSummary> = state
        .promises
        .iter()
        .map(|(id, promise)| (id, PromiseSummary::from_stored(promise)))
        .collect();
    let tasks: BTreeMap<&String, _> = state
        .tasks
        .iter()
        .map(|(id, task)| {
            (
                id,
                serde_json::json!({
                    "state": task.state,
                    "version": task.version,
                    "resumes": task.resumes,
                    "ttl": task.ttl,
                    "pid": task.pid,
                    "timeoutAt": task.timeout_at,
                }),
            )
        })
        .collect();
    let callbacks: BTreeMap<&String, Vec<String>> = state
        .callbacks
        .iter()
        .map(|(id, awaiters)| {
            let mut awaiters = awaiters.clone();
            awaiters.sort();
            (id, awaiters)
        })
        .collect();
    let listeners: BTreeMap<&String, Vec<String>> = state
        .listeners
        .iter()
        .map(|(id, listeners)| {
            let mut listeners = listeners.clone();
            listeners.sort();
            (id, listeners)
        })
        .collect();
    serde_json::to_string(&serde_json::json!({
        "promises": promises,
        "tasks": tasks,
        "callbacks": callbacks,
        "listeners": listeners,
    }))
    .unwrap_or_default()
}

/// Task state relevant to timeout and fencing decisions. Outbox entries are
/// deliberately excluded: re-arming a timer is not a task transition.
pub fn task_view(state: &OriginState) -> String {
    let tasks: BTreeMap<&String, _> = state
        .tasks
        .iter()
        .map(|(id, task)| {
            (
                id,
                serde_json::json!({
                    "state": task.state,
                    "version": task.version,
                    "resumes": task.resumes,
                    "ttl": task.ttl,
                    "pid": task.pid,
                    "timeoutAt": task.timeout_at,
                    "acquiredAt": state.task_acquired_at.get(id),
                }),
            )
        })
        .collect();
    serde_json::to_string(&tasks).unwrap_or_default()
}

/// A task timeout that does not match the armed state, version, and deadline
/// must not change the task. This covers early delivery, duplicate delivery,
/// and a timeout left over from an earlier acquisition.
pub fn check_task_timeout_transition(
    before: &OriginState,
    after: &OriginState,
    request: &RawRequest,
    now: i64,
) -> Result<(), Violation> {
    if request.kind != "task.timeout" {
        return Ok(());
    }
    let data: Value = match serde_json::from_str(request.data.get()) {
        Ok(data) => data,
        Err(_) => return Ok(()),
    };
    let Some(id) = data.get("id").and_then(Value::as_str) else {
        return Ok(());
    };
    let Some(version) = data
        .get("version")
        .and_then(Value::as_i64)
        .and_then(|version| i32::try_from(version).ok())
    else {
        return Ok(());
    };
    let Some(timeout_type) = data
        .get("type")
        .and_then(Value::as_i64)
        .and_then(|kind| i32::try_from(kind).ok())
    else {
        return Ok(());
    };
    let Some(timeout_at) = data.get("timeoutAt").and_then(Value::as_i64) else {
        return Ok(());
    };
    let armed_state = match timeout_type {
        TASK_TIMEOUT_TYPE_RETRY => "pending",
        TASK_TIMEOUT_TYPE_LEASE => "acquired",
        _ => return Ok(()),
    };
    let Some(task) = before.tasks.get(id) else {
        return Ok(());
    };
    let applies = task.state == armed_state
        && task.version == version
        && task.timeout_at == Some(timeout_at)
        && timeout_at <= now;
    if applies || task_view(before) == task_view(after) {
        return Ok(());
    }
    if timeout_at > now {
        return Err(Violation::new(
            "timeout_early",
            format!(
                "task timeout for {id} version {version} released the task at {now} before deadline {timeout_at}"
            ),
        ));
    }
    Err(Violation::new(
        "timeout_stale",
        format!(
            "task timeout for {id} version {version} at {timeout_at} changed the task armed at {:?} version {}",
            task.timeout_at, task.version
        ),
    ))
}

/// A timeout addressed to the other armed state must be ignored completely.
/// When version and deadline still match, the task projection alone cannot
/// show an early lease re-arm, so the caller also reports whether the request
/// changed the broker's execute or timer deliveries.
pub fn check_task_timeout_state(
    before: &OriginState,
    request: &RawRequest,
    now: i64,
    broker_changed: bool,
) -> Result<(), Violation> {
    if !broker_changed || request.kind != "task.timeout" {
        return Ok(());
    }
    let data: Value = match serde_json::from_str(request.data.get()) {
        Ok(data) => data,
        Err(_) => return Ok(()),
    };
    let Some(id) = data.get("id").and_then(Value::as_str) else {
        return Ok(());
    };
    let Some(version) = data
        .get("version")
        .and_then(Value::as_i64)
        .and_then(|version| i32::try_from(version).ok())
    else {
        return Ok(());
    };
    let Some(timeout_type) = data
        .get("type")
        .and_then(Value::as_i64)
        .and_then(|kind| i32::try_from(kind).ok())
    else {
        return Ok(());
    };
    let Some(timeout_at) = data.get("timeoutAt").and_then(Value::as_i64) else {
        return Ok(());
    };
    let armed_state = match timeout_type {
        TASK_TIMEOUT_TYPE_RETRY => "pending",
        TASK_TIMEOUT_TYPE_LEASE => "acquired",
        _ => return Ok(()),
    };
    let Some(task) = before.tasks.get(id) else {
        return Ok(());
    };
    let due_promises = before
        .promises
        .values()
        .any(|promise| promise.is_pending() && promise.timeout_at <= now);
    if due_promises
        || task.state == armed_state
        || task.version != version
        || task.timeout_at != Some(timeout_at)
    {
        return Ok(());
    }
    Err(Violation::new(
        "timeout_stale",
        format!(
            "task timeout for {id} version {version} at {timeout_at} addressed {} while the task was {} and changed broker deliveries",
            armed_state, task.state
        ),
    ))
}

/// An acquire attempted after the promise deadline must not run. The
/// pipeline's pre-dispatch timeout projection settles the promise and
/// fulfills the task before the acquire handler, so that projection is the
/// only expected durable change.
pub fn check_acquire_expired_promise(
    before: &OriginState,
    after: &OriginState,
    request: &RawRequest,
    status: i64,
    now: i64,
) -> Result<(), Violation> {
    if request.kind != "task.acquire" {
        return Ok(());
    }
    let data: Value = match serde_json::from_str(request.data.get()) {
        Ok(data) => data,
        Err(_) => return Ok(()),
    };
    let Some(id) = data.get("id").and_then(Value::as_str) else {
        return Ok(());
    };
    let Some(version) = data
        .get("version")
        .and_then(Value::as_i64)
        .and_then(|version| i32::try_from(version).ok())
    else {
        return Ok(());
    };
    let Some(task) = before.tasks.get(id) else {
        return Ok(());
    };
    let Some(promise) = before.promises.get(id) else {
        return Ok(());
    };
    if task.state != "pending"
        || task.version != version
        || !promise.is_pending()
        || promise.timeout_at > now
    {
        return Ok(());
    }
    if status != 409 {
        return Err(Violation::new(
            "acquire_expired_promise",
            format!(
                "acquire for {id} version {version} returned {status} after promise deadline {}",
                promise.timeout_at
            ),
        ));
    }
    let mut expected = before.clone();
    durable_nats::promises::apply_timeouts(&mut expected, now);
    if durable_view(&expected) != durable_view(after) || task_view(&expected) != task_view(after) {
        return Err(Violation::new(
            "acquire_expired_promise",
            format!("acquire for {id} version {version} changed state beyond timeout expiry"),
        ));
    }
    Ok(())
}

pub fn check_timer_transition(
    before: &OriginState,
    after: &OriginState,
    now: i64,
) -> Result<(), Violation> {
    for (id, after_promise) in &after.promises {
        let Some(before_promise) = before.promises.get(id) else {
            continue;
        };
        if !before_promise.is_pending() || !after_promise.is_settled() {
            continue;
        }
        let timeout_settlement = after_promise.settled_at == Some(after_promise.timeout_at)
            && (after_promise.state == "rejected_timedout" || after_promise.is_timer());
        if timeout_settlement && now < after_promise.timeout_at {
            return Err(Violation::new(
                "timer_early",
                format!(
                    "promise {id} fired at {now} before deadline {}",
                    after_promise.timeout_at
                ),
            ));
        }
    }
    Ok(())
}

pub fn check_timer_progress(state: &OriginState, now: i64) -> Result<(), Violation> {
    let mut ids: Vec<&String> = state.promises.keys().collect();
    ids.sort();
    for id in ids {
        let promise = &state.promises[id];
        if promise.is_pending() && promise.timeout_at <= now {
            return Err(Violation::new(
                "timer_progress",
                format!(
                    "promise {id} still pending at {now} after deadline {}",
                    promise.timeout_at
                ),
            ));
        }
    }
    Ok(())
}

pub fn check_progress(state: &OriginState, now: i64, root: &str) -> Result<(), Violation> {
    let mut task_ids: Vec<&String> = state.tasks.keys().collect();
    task_ids.sort();
    for id in task_ids {
        let task = &state.tasks[id];
        let Some(promise) = state.promises.get(id) else {
            continue;
        };
        if promise.is_settled() {
            continue;
        }
        match task.state.as_str() {
            "fulfilled" => {}
            "suspended" => {
                let awaited: Vec<&String> = state
                    .callbacks
                    .iter()
                    .filter(|(_, awaiters)| awaiters.iter().any(|awaiter| awaiter == id))
                    .map(|(awaited, _)| awaited)
                    .collect();
                let waiting_legitimately = awaited.iter().any(|awaited_id| {
                    state.promises.get(*awaited_id).is_some_and(|awaited| {
                        awaited.is_pending() && awaited.is_external() && awaited.timeout_at > now
                    })
                });
                if !waiting_legitimately {
                    return Err(Violation::new(
                        "progress",
                        format!("task {id} is suspended without a pending external wait at {now}"),
                    ));
                }
            }
            other => {
                return Err(Violation::new(
                    "progress",
                    format!("task {id} is still {other} at {now} after quiescing"),
                ));
            }
        }
    }

    if let Some(root_promise) = state.promises.get(root) {
        if root_promise.is_pending()
            && !state
                .tasks
                .get(root)
                .is_some_and(|task| task.state == "suspended")
        {
            return Err(Violation::new(
                "progress",
                format!("root {root} is not terminal after quiescing"),
            ));
        }
    }
    Ok(())
}
