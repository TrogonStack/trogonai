use serde::Serialize;
use serde_json::value::RawValue;
use std::collections::HashMap;

use crate::events::{self, OwnershipLossReason, SettlementOutcome, TimerKind};
use crate::protocol::{
    new_corr_id, ExecuteMsg, ExecuteMsgData, ExecuteMsgHead, ExecuteMsgTaskRef, OutgoingMessage,
    OutgoingTimeout, RequestHead, ResponseHead, TaskAcquireData, TaskContinueData, TaskCreateData,
    TaskFenceData, TaskFulfillData, TaskGetData, TaskHaltData, TaskHeartbeatData, TaskParkedReason,
    TaskParking, TaskReleaseData, TaskRetryDecision, TaskSearchData, TaskSearchResponseData,
    TaskSuspendData, TaskTimeoutData, UnblockMsg, UnblockMsgData, UnblockMsgHead,
    WorkerAnnounceData, WorkerAnnounceResponseData, WorkerFunction, RETRY_POLICY_MISMATCH_CODE,
    TAG_FN_VERSION, VERSION, VERSION_MISMATCH_CODE,
};
use crate::store::{OriginState, StoredTask};
use crate::stream::{publish_subject, task_timeout_subject, versioned_worker_subject};

pub use crate::protocol::{TASK_TIMEOUT_TYPE_LEASE, TASK_TIMEOUT_TYPE_RETRY};

// ---- Outbox helpers ----

/// Replaces the latest queued timeout for the same subject, or appends when
/// there is none or a request has already claimed it for publishing, so the
/// claimed operation still reaches the broker before this one.
pub fn upsert_timeout(state: &mut OriginState, t: OutgoingTimeout) {
    match state
        .timeouts
        .iter_mut()
        .rev()
        .find(|existing| existing.subject == t.subject)
    {
        Some(existing) if existing.lease.is_none() => *existing = t,
        _ => state.timeouts.push(t),
    }
}

/// Replaces the latest queued message with the same key, or appends when there
/// is none or a request has already claimed it for publishing.
pub fn upsert_message(state: &mut OriginState, key: &str, address: &str, message: Box<RawValue>) {
    match state.messages.iter_mut().rev().find(|m| m.key == key) {
        Some(m) if m.lease.is_none() => {
            m.address = address.to_owned();
            m.message = message;
        }
        _ => state.messages.push(OutgoingMessage {
            lease: None,
            key: key.to_owned(),
            address: address.to_owned(),
            headers: None,
            message,
            confirm: false,
        }),
    }
}

/// Upserts an execute message for the task into the outbox. The dispatch time
/// is zero for callers that only need the message shape; dispatch paths use
/// [`upsert_execute_msg_at`] so parking diagnostics carry the engine clock.
pub fn upsert_execute_msg(state: &mut OriginState, task_id: &str) {
    upsert_execute_msg_at(state, task_id, 0);
}

/// Upserts the execute intent and, for a versioned task, records the parked
/// diagnostics for this dispatch. The task version and lease are untouched.
pub fn upsert_execute_msg_at(state: &mut OriginState, task_id: &str, now: i64) {
    let (addr, version, origin, parking) = {
        let p = match state.promises.get(task_id) {
            Some(p) => p,
            None => return,
        };
        let target = match p.tags.get(crate::protocol::TAG_TARGET) {
            Some(a) if !a.is_empty() => a.clone(),
            _ => return,
        };
        let function_version = p.tags.get(TAG_FN_VERSION).cloned();
        let function = p
            .tags
            .get(crate::versions::TAG_FN)
            .cloned()
            .unwrap_or_default();
        let addr = match function_version.as_deref() {
            Some(version) if !function.is_empty() => versioned_worker_address(&target, version),
            _ => target.clone(),
        };
        let version = state.tasks.get(task_id).map(|t| t.version).unwrap_or(0);
        let parking = function_version.map(|required_version| TaskParking {
            reason: TaskParkedReason::VersionUnavailable,
            function,
            version: required_version,
            subject: addr.clone(),
            dispatch_count: 0,
            last_dispatch_at: now,
        });
        (addr, version, state.origin.clone(), parking)
    };

    let msg = ExecuteMsg {
        kind: "execute".to_owned(),
        head: ExecuteMsgHead {
            server_url: state.server_url.clone(),
        },
        data: ExecuteMsgData {
            task: ExecuteMsgTaskRef {
                id: task_id.to_owned(),
                version,
                origin,
            },
        },
    };
    let Some(raw) = crate::protocol::to_raw_value(&msg) else {
        return;
    };
    let key = format!("execute:{}", task_id);
    upsert_message(state, &key, &addr, raw);
    if let Some(mut parking) = parking {
        let previous = state
            .tasks
            .get(task_id)
            .and_then(|task| task.parked.as_ref())
            .map(|parked| parked.dispatch_count)
            .unwrap_or(0);
        parking.dispatch_count = previous.saturating_add(1);
        if let Some(task) = state.tasks.get_mut(task_id) {
            task.parked = Some(parking);
        }
    }
}

/// Appends the version token only to an existing worker target. Any other
/// target keeps its address byte for byte.
fn versioned_worker_address(target: &str, version: &str) -> String {
    if crate::protocol::validate_function_version(version).is_err() {
        return target.to_owned();
    }
    let Some(subject) = target.strip_prefix("nats://") else {
        return target.to_owned();
    };
    let Some(group) = subject.strip_prefix("workers.") else {
        return target.to_owned();
    };
    if group.is_empty() || group.ends_with('.') {
        return target.to_owned();
    }
    format!("nats://workers.{group}.{version}")
}

fn task_is_versioned(state: &OriginState, task_id: &str) -> bool {
    state
        .promises
        .get(task_id)
        .is_some_and(|promise| promise.tags.contains_key(TAG_FN_VERSION))
}

/// Upserts an unblock message for a single listener address.
pub fn upsert_unblock_msg(state: &mut OriginState, promise_id: &str, addr: &str) {
    let promise = match state.promises.get(promise_id) {
        Some(sp) => sp.to_promise(),
        None => return,
    };
    let msg = UnblockMsg {
        kind: "unblock".to_owned(),
        head: UnblockMsgHead {
            server_url: state.server_url.clone(),
        },
        data: UnblockMsgData {
            promise: Some(promise),
        },
    };
    let Some(raw) = crate::protocol::to_raw_value(&msg) else {
        return;
    };
    let key = format!("unblock:{}:{}", promise_id, addr);
    upsert_message(state, &key, addr, raw);
}

/// Registers a JetStream @at schedule for the task's timeout.
pub fn append_task_timeout(state: &mut OriginState, task_id: &str, timeout_type: i32) {
    let (timeout_at, version, origin) = {
        let task = match state.tasks.get(task_id) {
            Some(t) => t,
            None => return,
        };
        let timeout_at = match task.timeout_at {
            Some(t) => t,
            None => return,
        };
        (timeout_at, task.version, state.origin.clone())
    };

    let subject = task_timeout_subject(&origin, task_id);
    let schedule_at = crate::protocol::schedule_at(timeout_at);
    let target = publish_subject(&origin);

    #[derive(Serialize)]
    struct TaskTimeoutMsg<'a> {
        kind: &'a str,
        head: crate::protocol::RequestHead,
        data: crate::protocol::TaskTimeoutData,
    }

    let msg = TaskTimeoutMsg {
        kind: "task.timeout",
        head: crate::protocol::RequestHead {
            corr_id: new_corr_id(),
            version: VERSION.to_owned(),
            origin: origin.clone(),
            debug_time: None,
        },
        data: crate::protocol::TaskTimeoutData {
            id: task_id.to_owned(),
            version,
            timeout_type,
            timeout_at,
        },
    };
    let Some(raw) = crate::protocol::to_raw_value(&msg) else {
        return;
    };

    let mut headers = HashMap::new();
    headers.insert(
        "Workflow-Reply-To".to_owned(),
        "workflow.internal.noreply".to_owned(),
    );

    upsert_timeout(
        state,
        OutgoingTimeout {
            source: crate::protocol::TimeoutSource::Request,
            lease: None,
            op: "publish".to_owned(),
            subject,
            schedule_at,
            target,
            headers: Some(headers),
            message: Some(raw),
        },
    );
}

/// Cancels any pending task timeout schedule.
pub fn purge_task_timeout(state: &mut OriginState, task_id: &str) {
    upsert_timeout(
        state,
        OutgoingTimeout {
            source: crate::protocol::TimeoutSource::Request,
            lease: None,
            op: "purge".to_owned(),
            subject: task_timeout_subject(&state.origin, task_id),
            schedule_at: String::new(),
            target: String::new(),
            headers: None,
            message: None,
        },
    );
}

/// Returns all promises sharing the same workflow:branch as the task's promise,
/// excluding the task's own promise.
fn preload_promises(state: &OriginState, task_id: &str) -> Vec<crate::protocol::Promise> {
    preload_with_awaited(state, task_id, &[])
}

fn preload_with_awaited(
    state: &OriginState,
    task_id: &str,
    awaited: &[String],
) -> Vec<crate::protocol::Promise> {
    let branch = match state.promises.get(task_id) {
        Some(p) => p
            .tags
            .get(crate::protocol::TAG_BRANCH)
            .cloned()
            .unwrap_or_default(),
        None => return Vec::new(),
    };
    if branch.is_empty() {
        return Vec::new();
    }
    let archived = awaited
        .iter()
        .filter(|id| !state.promises.contains_key(*id))
        .filter_map(|id| state.archives.promise(id));
    state
        .promises
        .values()
        .chain(archived)
        .filter(|sp| {
            sp.id != task_id
                && sp
                    .tags
                    .get(crate::protocol::TAG_BRANCH)
                    .map(|b| b == &branch)
                    .unwrap_or(false)
        })
        .map(|sp| sp.to_promise())
        .collect()
}

/// The instant at which an acquisition made under a configured execution
/// limit must stop owning the task. Acquisitions recorded without a limit
/// have no deadline.
fn execution_deadline(state: &OriginState, task_id: &str) -> Option<i64> {
    let limit = state.task_execution_limit?;
    let acquired_at = *state.task_acquired_at.get(task_id)?;
    Some(acquired_at.saturating_add(limit))
}

/// Lease deadline for an acquisition or heartbeat. The execution limit caps
/// the lease so ownership cannot continue past it even when the broker
/// delivers the timeout late.
fn lease_deadline(state: &OriginState, task_id: &str, now: i64, ttl: i64) -> i64 {
    let lease = now.saturating_add(ttl);
    match execution_deadline(state, task_id) {
        Some(deadline) => lease.min(deadline),
        None => lease,
    }
}

fn arm_lease(state: &mut OriginState, task_id: &str, now: i64, ttl: i64) {
    let expires_at = lease_deadline(state, task_id, now, ttl);
    if let Some(task) = state.tasks.get_mut(task_id) {
        task.timeout_at = Some(expires_at);
    }
    append_task_timeout(state, task_id, TASK_TIMEOUT_TYPE_LEASE);
}

/// True while a retained retry envelope keeps the task from being offered.
fn retry_not_due(task: &StoredTask, now: i64) -> bool {
    task.next_retry_at.is_some_and(|retry_at| retry_at > now)
}

/// Arms the retry timer and, when the retry envelope is due, the execute
/// intent. A retained `nextRetryAt` in the future suppresses early offers and
/// makes the retry timer the first publisher of the next execute intent.
pub fn schedule_pending_offer(state: &mut OriginState, task_id: &str, now: i64) {
    let next_retry_at = state.tasks.get(task_id).and_then(|t| t.next_retry_at);
    let delayed = next_retry_at.is_some_and(|retry_at| retry_at > now);
    let versioned = task_is_versioned(state, task_id);
    let timeout_at = match next_retry_at {
        Some(retry_at) if retry_at > now => retry_at,
        _ if versioned => now.saturating_add(crate::constants::VERSIONED_TASK_REOFFER_MS),
        _ => now.saturating_add(state.retry_ttl),
    };
    if let Some(task) = state.tasks.get_mut(task_id) {
        task.timeout_at = Some(timeout_at);
        if delayed {
            task.parked = None;
        }
    }
    if !delayed {
        upsert_execute_msg_at(state, task_id, now);
    }
    append_task_timeout(state, task_id, TASK_TIMEOUT_TYPE_RETRY);
}

fn retry_policy_mismatch(
    kind: &str,
    corr_id: &str,
    retained: &crate::protocol::RetryPolicyId,
    provided: &crate::protocol::RetryPolicyId,
) -> Vec<u8> {
    crate::protocol::response(
        kind,
        corr_id,
        409,
        serde_json::json!({
            "code": RETRY_POLICY_MISMATCH_CODE,
            "message": "retry policy mismatch",
            "expectedPolicyId": retained.as_str(),
            "providedPolicyId": provided.as_str(),
        }),
    )
}

fn version_mismatch_response(kind: &str, corr_id: &str, function: &str, version: &str) -> Vec<u8> {
    crate::protocol::response(
        kind,
        corr_id,
        409,
        serde_json::json!({
            "code": VERSION_MISMATCH_CODE,
            "reason": VERSION_MISMATCH_CODE,
            "message": "worker does not serve the recorded function version",
            "function": function,
            "version": version,
        }),
    )
}

/// Returns an acquisition to the runnable state exactly as a lease timeout
/// does, so the interrupted-effect policy is shared with lease expiry.
fn release_acquisition_to_pending(
    state: &mut OriginState,
    task_id: &str,
    now: i64,
    reason: OwnershipLossReason,
) {
    if let Some(task) = state.tasks.get_mut(task_id) {
        mark_pending(task);
    }
    state.task_acquired_at.remove(task_id);
    schedule_pending_offer(state, task_id, now);
    events::emit(events::OperationalEvent::TaskOwnershipLost { reason });
}

pub(crate) fn mark_pending(task: &mut StoredTask) {
    task.state = "pending".to_owned();
    task.ttl = None;
    task.pid = None;
    task.attempt_ended = true;
}

/// Marks the acquisition of an attempt on the task record. The first
/// acquisition starts attempt 1; an acquisition after a lease loss or release
/// starts the next attempt. A resume after suspension continues the same
/// attempt.
fn begin_attempt(task: &mut StoredTask) {
    task.attempt = Some(match task.attempt {
        Some(attempt) if task.attempt_ended => attempt.saturating_add(1),
        Some(attempt) => attempt,
        None => 1,
    });
    task.attempt_ended = false;
}

// ---- Handlers ----

pub fn handle_task_get(
    state: &OriginState,
    head: &RequestHead,
    data: &TaskGetData,
    now: i64,
) -> Vec<u8> {
    let task = match state.tasks.get(&data.id) {
        None => return crate::protocol::response("task.get", &head.corr_id, 404, "not found"),
        Some(t) => t,
    };
    let promise = match state.promises.get(&data.id) {
        None => return crate::protocol::response("task.get", &head.corr_id, 404, "not found"),
        Some(p) => p,
    };
    let t = if promise.is_pending() && promise.timeout_at > now {
        task.to_task()
    } else {
        // A task whose promise is no longer live is observed as fulfilled.
        crate::protocol::Task {
            id: task.id.clone(),
            state: "fulfilled".to_owned(),
            version: task.version,
            resumes: Vec::new(),
            ttl: None,
            pid: None,
            attempt: task.attempt,
            attempt_count: task.attempt_count,
            policy_id: task.policy_id.clone(),
            failure_class: task.failure_class,
            next_retry_at: task.next_retry_at,
            parked: task.parked.clone(),
        }
    };
    crate::protocol::response(
        "task.get",
        &head.corr_id,
        200,
        serde_json::json!({"task": t}),
    )
}

pub fn handle_task_search(
    state: &OriginState,
    head: &RequestHead,
    data: &TaskSearchData,
    _now: i64,
) -> Vec<u8> {
    let limit = data
        .limit
        .unwrap_or(crate::protocol::SEARCH_LIMIT_DEFAULT)
        .min(crate::protocol::SEARCH_LIMIT_MAX) as usize;

    let mut ids: Vec<&String> = state
        .tasks
        .iter()
        .filter(|(_, t)| data.state.as_deref().map(|s| t.state == s).unwrap_or(true))
        .map(|(id, _)| id)
        .collect();
    ids.sort();

    let start = match &data.cursor {
        None => 0,
        Some(cursor) => ids.partition_point(|id| id.as_str() <= cursor.as_str()),
    };
    let remaining = &ids[start..];
    let page: Vec<&String> = remaining.iter().take(limit).copied().collect();
    let next_cursor = if page.len() < remaining.len() {
        page.last().map(|id| (*id).clone())
    } else {
        None
    };

    let tasks: Vec<crate::protocol::Task> =
        page.iter().map(|id| state.tasks[*id].to_task()).collect();

    crate::protocol::response(
        "task.search",
        &head.corr_id,
        200,
        TaskSearchResponseData {
            tasks,
            cursor: next_cursor,
        },
    )
}

/// Rejects malformed declarations before they reach the fence or announce.
pub fn validate_worker_declaration(declaration: &[WorkerFunction]) -> Result<(), String> {
    if declaration.len() > crate::constants::MAX_WORKER_DECLARATION_PAIRS {
        return Err(format!(
            "worker declaration exceeds {} pairs",
            crate::constants::MAX_WORKER_DECLARATION_PAIRS
        ));
    }
    for pair in declaration {
        if pair.function.is_empty() {
            return Err("worker declaration function must not be empty".to_owned());
        }
        if let Some(version) = pair.version.as_deref() {
            crate::protocol::validate_function_version(version)
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn parked_matches_announce(
    state: &OriginState,
    task_id: &str,
    group: &str,
    declaration: &[WorkerFunction],
    now: i64,
) -> bool {
    let Some(task) = state.tasks.get(task_id) else {
        return false;
    };
    if task.state != "pending" || task.next_retry_at.is_some_and(|retry_at| retry_at > now) {
        return false;
    }
    let Some(parked) = task.parked.as_ref() else {
        return false;
    };
    // Do not re-offer the same bounded prefix when several announces arrive
    // in one engine tick. The first dispatch of a parking episode is allowed;
    // subsequent dispatches at the same instant already had their wake.
    if parked.last_dispatch_at == now && parked.dispatch_count > 1 {
        return false;
    }
    declaration.iter().any(|pair| {
        let Some(version) = pair.version.as_deref() else {
            return false;
        };
        if pair.function != parked.function {
            return false;
        }
        format!("nats://{}", versioned_worker_subject(group, version)) == parked.subject
    })
}

/// Re-offers parked versioned tasks that match the announced worker. The
/// declaration is a wake signal only; no roster is stored.
pub fn handle_worker_announce(
    state: &mut OriginState,
    head: &RequestHead,
    data: &WorkerAnnounceData,
    now: i64,
) -> Vec<u8> {
    let mut ids: Vec<String> = state.tasks.keys().cloned().collect();
    // Oldest dispatch first, then least-dispatched, so repeated announces do
    // not keep selecting the same bounded prefix of a large parked fleet.
    ids.sort_by_key(|id| {
        let parked = state.tasks.get(id).and_then(|task| task.parked.as_ref());
        (
            parked.map(|p| p.last_dispatch_at).unwrap_or(i64::MAX),
            parked.map(|p| p.dispatch_count).unwrap_or(u64::MAX),
            id.clone(),
        )
    });
    let mut reoffered = 0usize;
    let mut truncated = false;
    for id in ids {
        if !parked_matches_announce(state, &id, &data.group, &data.declaration, now) {
            continue;
        }
        if reoffered >= crate::constants::MAX_PARKED_WAKE_PER_ANNOUNCE {
            truncated = true;
            break;
        }
        schedule_pending_offer(state, &id, now);
        reoffered += 1;
    }
    crate::protocol::response(
        "worker.announce",
        &head.corr_id,
        200,
        WorkerAnnounceResponseData {
            reoffered,
            truncated,
        },
    )
}

pub fn handle_task_create(
    state: &mut OriginState,
    head: &RequestHead,
    data: &TaskCreateData,
    now: i64,
) -> Vec<u8> {
    let action = match &data.parsed_action {
        Some(a) => a.clone(),
        None => return crate::protocol::response("task.create", &head.corr_id, 400, "bad request"),
    };
    if let Err(error) = crate::protocol::validate_function_version_tag(&action.tags) {
        return crate::protocol::invalid_function_version_response(
            "task.create",
            &head.corr_id,
            &error,
        );
    }
    let task_id = action.id.clone();

    if !action
        .tags
        .get(crate::protocol::TAG_TARGET)
        .map(|s| !s.is_empty())
        .unwrap_or(false)
        || crate::protocol::tags_timer_targeted(&action.tags)
    {
        return crate::protocol::response("task.create", &head.corr_id, 400, "bad request");
    }

    // Promise exists: the target check applies before looking at the task, so
    // a targetless promise returns 422 even if a task also exists.
    if let Some(promise) = state.promises.get(&task_id) {
        if !promise.has_target() {
            return crate::protocol::response(
                "task.create",
                &head.corr_id,
                422,
                "promise has no target",
            );
        }

        // Task already exists.
        if let Some(task) = state.tasks.get(&task_id).cloned() {
            match task.state.as_str() {
                "pending" => {
                    if retry_not_due(&task, now) {
                        return crate::protocol::response(
                            "task.create",
                            &head.corr_id,
                            409,
                            "conflict",
                        );
                    }
                    // Re-acquisition has no declaration field; the nested
                    // action tags are the caller's declaration. Apply the
                    // same fence before any timeout, lease, or task mutation.
                    if let Some(required_version) = promise.tags.get(TAG_FN_VERSION) {
                        let required_function = promise
                            .tags
                            .get(crate::versions::TAG_FN)
                            .map(String::as_str)
                            .unwrap_or_default();
                        let serves = action.tags.get(crate::versions::TAG_FN).map(String::as_str)
                            == Some(required_function)
                            && action.tags.get(TAG_FN_VERSION).map(String::as_str)
                                == Some(required_version.as_str());
                        if !serves {
                            return version_mismatch_response(
                                "task.create",
                                &head.corr_id,
                                required_function,
                                required_version,
                            );
                        }
                    }
                    // Re-acquire pending task.
                    purge_task_timeout(state, &task_id);
                    if state.task_execution_limit.is_some() {
                        state.task_acquired_at.insert(task_id.clone(), now);
                    } else {
                        state.task_acquired_at.remove(&task_id);
                    }
                    let task = state.tasks.get_mut(&task_id).unwrap();
                    task.state = "acquired".to_owned();
                    task.version += 1;
                    task.resumes = Vec::new();
                    task.ttl = Some(data.ttl);
                    task.pid = Some(data.pid.clone());
                    task.parked = None;
                    begin_attempt(task);
                    arm_lease(state, &task_id, now, data.ttl);
                    events::emit(events::OperationalEvent::TaskAcquired {
                        transport: events::current_transport(),
                    });
                    let t = state.tasks[&task_id].to_task();
                    let p = state.promises[&task_id].to_promise();
                    let preload = preload_promises(state, &task_id);
                    return crate::protocol::response(
                        "task.create",
                        &head.corr_id,
                        200,
                        serde_json::json!({"task": t, "promise": p, "preload": preload}),
                    );
                }
                "fulfilled" => {
                    let t = state.tasks[&task_id].to_task();
                    let p = state.promises[&task_id].to_promise();
                    let preload = preload_promises(state, &task_id);
                    return crate::protocol::response(
                        "task.create",
                        &head.corr_id,
                        200,
                        serde_json::json!({"task": t, "promise": p, "preload": preload}),
                    );
                }
                _ => {
                    return crate::protocol::response(
                        "task.create",
                        &head.corr_id,
                        409,
                        "task already exists in conflicting state",
                    );
                }
            }
        }

        // Promise exists with a target but the task is missing → 409.
        return crate::protocol::response(
            "task.create",
            &head.corr_id,
            409,
            "task missing for targeted promise",
        );
    }

    // Task does not exist: create promise + task atomically. The fence runs
    // only after the existing-promise idempotent paths above.
    if let Some(evicted) = crate::retention::evicted_create(state, &task_id, &action.tags) {
        return match evicted {
            Ok(promise) => {
                let mut task = StoredTask::pending(task_id, None);
                task.state = "fulfilled".to_owned();
                crate::protocol::response(
                    "task.create",
                    &head.corr_id,
                    200,
                    serde_json::json!({"task": task.to_task(), "promise": promise, "preload": []}),
                )
            }
            Err(gone) => crate::protocol::response("task.create", &head.corr_id, 410, gone),
        };
    }
    if let Some(parent) = crate::cancellation::canceled_parent(state, &action.id, &action.tags) {
        return crate::cancellation::parent_canceled_response(
            "task.create",
            &head.corr_id,
            &parent,
        );
    }
    if let Some(run) = crate::archive::archived_owner(state, &action.id, &action.tags) {
        return crate::archive::run_archived_response("task.create", &head.corr_id, &run);
    }
    let (promise_id, _, _) = crate::promises::apply_promise_create(state, &action, now, now);
    let sp_is_pending = state.promises[&promise_id].is_pending();

    if sp_is_pending {
        let task = StoredTask {
            id: task_id.clone(),
            state: "acquired".to_owned(),
            version: 1,
            resumes: Vec::new(),
            ttl: Some(data.ttl),
            pid: Some(data.pid.clone()),
            timeout_at: None,
            attempt: Some(1),
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        };
        state.tasks.insert(task_id.clone(), task);
        if state.task_execution_limit.is_some() {
            state.task_acquired_at.insert(task_id.clone(), now);
        }
        arm_lease(state, &task_id, now, data.ttl);
        events::emit(events::OperationalEvent::TaskAcquired {
            transport: events::current_transport(),
        });
        let t = state.tasks[&task_id].to_task();
        let p = state.promises[&task_id].to_promise();
        let preload = preload_promises(state, &task_id);
        return crate::protocol::response(
            "task.create",
            &head.corr_id,
            200,
            serde_json::json!({"task": t, "promise": p, "preload": preload}),
        );
    }

    // Promise already settled.
    let task = StoredTask {
        id: task_id.clone(),
        state: "fulfilled".to_owned(),
        version: 0,
        resumes: Vec::new(),
        ttl: None,
        pid: None,
        timeout_at: None,
        attempt: None,
        attempt_ended: false,
        attempt_count: None,
        policy_id: None,
        failure_class: None,
        next_retry_at: None,
        parked: None,
    };
    state.tasks.insert(task_id.clone(), task);
    let t = state.tasks[&task_id].to_task();
    let p = state.promises[&task_id].to_promise();
    let preload = preload_promises(state, &task_id);
    crate::protocol::response(
        "task.create",
        &head.corr_id,
        200,
        serde_json::json!({"task": t, "promise": p, "preload": preload}),
    )
}

pub(crate) fn acquire_task(task: &mut StoredTask, pid: String, ttl: i64) {
    task.state = "acquired".to_owned();
    task.version += 1;
    task.resumes = Vec::new();
    task.ttl = Some(ttl);
    task.pid = Some(pid);
    task.parked = None;
    begin_attempt(task);
}

pub fn handle_task_acquire(
    state: &mut OriginState,
    head: &RequestHead,
    data: &TaskAcquireData,
    now: i64,
) -> Vec<u8> {
    if let Err(message) = validate_worker_declaration(&data.declaration) {
        return crate::protocol::response(
            "task.acquire",
            &head.corr_id,
            400,
            serde_json::json!({
                "code": "invalid_worker_declaration",
                "message": message,
            }),
        );
    }
    let task = match state.tasks.get(&data.id) {
        None => return crate::protocol::response("task.acquire", &head.corr_id, 404, "not found"),
        Some(t) => t.clone(),
    };
    let promise_ok = state
        .promises
        .get(&data.id)
        .map(|p| p.is_pending() && p.timeout_at > now)
        .unwrap_or(false);
    if !promise_ok {
        return crate::protocol::response("task.acquire", &head.corr_id, 409, "conflict");
    }
    let version = data.version.unwrap_or(-1);
    if task.state != "pending" || task.version != version {
        return crate::protocol::response("task.acquire", &head.corr_id, 409, "conflict");
    }
    if retry_not_due(&task, now) {
        return crate::protocol::response("task.acquire", &head.corr_id, 409, "conflict");
    }
    // Claim-time admission fence: a worker that did not declare the recorded
    // function version must not consume the task. This runs before any state
    // mutation, so a refusal changes no lease version, attempt, or retry.
    if let Some(required_version) = state
        .promises
        .get(&data.id)
        .and_then(|promise| promise.tags.get(TAG_FN_VERSION))
    {
        let required_function = state
            .promises
            .get(&data.id)
            .and_then(|promise| promise.tags.get(crate::versions::TAG_FN))
            .cloned()
            .unwrap_or_default();
        let serves = data.declaration.iter().any(|pair| {
            if pair.function != required_function {
                return false;
            }
            pair.version.as_deref() == Some(required_version.as_str())
        });
        if !serves {
            return version_mismatch_response(
                "task.acquire",
                &head.corr_id,
                &required_function,
                required_version,
            );
        }
    }
    purge_task_timeout(state, &data.id);
    if state.task_execution_limit.is_some() {
        state.task_acquired_at.insert(data.id.clone(), now);
    } else {
        state.task_acquired_at.remove(&data.id);
    }
    let task = state.tasks.get_mut(&data.id).unwrap();
    acquire_task(task, data.pid.clone(), data.ttl);
    arm_lease(state, &data.id, now, data.ttl);
    events::emit(events::OperationalEvent::TaskAcquired {
        transport: events::current_transport(),
    });
    let t = state.tasks[&data.id].to_task();
    let p = state.promises[&data.id].to_promise();
    let preload = preload_promises(state, &data.id);
    crate::protocol::response(
        "task.acquire",
        &head.corr_id,
        200,
        serde_json::json!({"task": t, "promise": p, "preload": preload}),
    )
}

pub fn handle_task_release(
    state: &mut OriginState,
    head: &RequestHead,
    data: &TaskReleaseData,
    now: i64,
) -> Vec<u8> {
    let task = match state.tasks.get(&data.id) {
        None => return crate::protocol::response("task.release", &head.corr_id, 404, "not found"),
        Some(t) => t.clone(),
    };
    let promise_ok = state
        .promises
        .get(&data.id)
        .map(|p| p.is_pending() && p.timeout_at > now)
        .unwrap_or(false);
    if !promise_ok {
        return crate::protocol::response("task.release", &head.corr_id, 409, "conflict");
    }
    let version = data.version.unwrap_or(-1);
    if task.state != "acquired" || task.version != version {
        return crate::protocol::response("task.release", &head.corr_id, 409, "conflict");
    }
    if let Some(decision) = data.retry.as_ref() {
        if let Some(retained) = task.policy_id.as_ref() {
            if retained != &decision.policy_id {
                return retry_policy_mismatch(
                    "task.release",
                    &head.corr_id,
                    retained,
                    &decision.policy_id,
                );
            }
        }
    }
    {
        let task = state.tasks.get_mut(&data.id).unwrap();
        if let Some(decision) = data.retry.as_ref() {
            apply_retry_decision(task, decision, now);
        }
        task.state = "pending".to_owned();
        task.ttl = None;
        task.pid = None;
        task.attempt_ended = true;
    }
    state.task_acquired_at.remove(&data.id);
    schedule_pending_offer(state, &data.id, now);
    crate::protocol::response("task.release", &head.corr_id, 200, serde_json::json!({}))
}

fn apply_retry_decision(task: &mut StoredTask, decision: &TaskRetryDecision, now: i64) {
    task.attempt_count = Some(task.attempt_count.unwrap_or(0).saturating_add(1));
    task.policy_id = Some(decision.policy_id.clone());
    task.failure_class = Some(decision.failure_class);
    task.next_retry_at = Some(now.saturating_add(decision.retry_after));
}

pub fn handle_task_suspend(
    state: &mut OriginState,
    head: &RequestHead,
    data: &TaskSuspendData,
    now: i64,
) -> Vec<u8> {
    let task = match state.tasks.get(&data.id) {
        None => return crate::protocol::response("task.suspend", &head.corr_id, 404, "not found"),
        Some(t) => t.clone(),
    };
    let promise_ok = state
        .promises
        .get(&data.id)
        .map(|p| p.is_pending() && p.timeout_at > now)
        .unwrap_or(false);
    if !promise_ok {
        return crate::protocol::response("task.suspend", &head.corr_id, 409, "conflict");
    }
    let version = data.version.unwrap_or(-1);
    if task.state != "acquired" || task.version != version {
        return crate::protocol::response("task.suspend", &head.corr_id, 409, "conflict");
    }

    // Validate all awaited promises exist and are external.
    for action in &data.parsed_actions {
        match state.promise(&action.awaited) {
            None => {
                return crate::protocol::response(
                    "task.suspend",
                    &head.corr_id,
                    422,
                    "awaited promise not found",
                );
            }
            Some(p) if !p.is_external() => {
                return crate::protocol::response(
                    "task.suspend",
                    &head.corr_id,
                    422,
                    "awaited promise is not external",
                );
            }
            Some(_) => {}
        }
    }

    let awaited_ids: Vec<String> = data
        .parsed_actions
        .iter()
        .map(|a| a.awaited.clone())
        .collect();

    // Should resume immediately only when an awaited promise from THIS call is
    // already settled; stale buffered resumes are dropped by suspension, per
    // the spec.
    let should_resume = awaited_ids
        .iter()
        .any(|id| state.promise(id).map(|p| p.is_settled()).unwrap_or(false));

    if should_resume {
        // Protocol contract: on a 300 the task stays acquired with its live
        // lease, and resumes are consumed here. Workers must derive wakeup
        // context from the returned preload, not from task.resumes.
        let task = state.tasks.get_mut(&data.id).unwrap();
        task.resumes = Vec::new();
        let preload = preload_with_awaited(state, &data.id, &awaited_ids);
        return crate::protocol::response(
            "task.suspend",
            &head.corr_id,
            300,
            serde_json::json!({"preload": preload}),
        );
    }

    // Register callbacks and suspend. Dedup so redelivered suspends cannot
    // register the same awaiter twice (which would double its resumes later).
    for id in &awaited_ids {
        let awaiters = state.callbacks.entry(id.clone()).or_default();
        if !awaiters.contains(&data.id) {
            awaiters.push(data.id.clone());
        }
    }
    let task = state.tasks.get_mut(&data.id).unwrap();
    task.state = "suspended".to_owned();
    task.ttl = None;
    task.pid = None;
    task.resumes = Vec::new();
    task.parked = None;
    task.timeout_at = None;
    state.task_acquired_at.remove(&data.id);
    let task_id = data.id.clone();
    purge_task_timeout(state, &task_id);
    crate::protocol::response("task.suspend", &head.corr_id, 200, serde_json::json!({}))
}

pub fn handle_task_halt(
    state: &mut OriginState,
    head: &RequestHead,
    data: &TaskHaltData,
    now: i64,
) -> Vec<u8> {
    let task = match state.tasks.get(&data.id) {
        None => return crate::protocol::response("task.halt", &head.corr_id, 404, "not found"),
        Some(t) => t.clone(),
    };
    if !state.promises.contains_key(&data.id) {
        return crate::protocol::response("task.halt", &head.corr_id, 404, "not found");
    }
    let promise_ok = state
        .promises
        .get(&data.id)
        .map(|p| p.is_pending() && p.timeout_at > now)
        .unwrap_or(false);
    if !promise_ok {
        return crate::protocol::response("task.halt", &head.corr_id, 409, "conflict");
    }
    if task.state == "fulfilled" {
        return crate::protocol::response("task.halt", &head.corr_id, 409, "task is fulfilled");
    }
    if task.state == "halted" {
        return crate::protocol::response("task.halt", &head.corr_id, 200, serde_json::json!({}));
    }
    let task = state.tasks.get_mut(&data.id).unwrap();
    task.state = "halted".to_owned();
    task.ttl = None;
    task.pid = None;
    task.parked = None;
    task.timeout_at = None;
    state.task_acquired_at.remove(&data.id);
    let task_id = data.id.clone();
    purge_task_timeout(state, &task_id);
    crate::protocol::response("task.halt", &head.corr_id, 200, serde_json::json!({}))
}

pub fn handle_task_continue(
    state: &mut OriginState,
    head: &RequestHead,
    data: &TaskContinueData,
    now: i64,
) -> Vec<u8> {
    let task = match state.tasks.get(&data.id) {
        None => return crate::protocol::response("task.continue", &head.corr_id, 404, "not found"),
        Some(t) => t.clone(),
    };
    if task.state != "halted" {
        return crate::protocol::response(
            "task.continue",
            &head.corr_id,
            409,
            "task is not halted",
        );
    }
    if !state.promises.contains_key(&data.id) {
        return crate::protocol::response("task.continue", &head.corr_id, 404, "not found");
    }
    let promise_ok = state
        .promises
        .get(&data.id)
        .map(|p| p.is_pending() && p.timeout_at > now)
        .unwrap_or(false);
    if !promise_ok {
        return crate::protocol::response("task.continue", &head.corr_id, 409, "conflict");
    }
    let task = state.tasks.get_mut(&data.id).unwrap();
    task.state = "pending".to_owned();
    let task_id = data.id.clone();
    schedule_pending_offer(state, &task_id, now);
    crate::protocol::response("task.continue", &head.corr_id, 200, serde_json::json!({}))
}

pub fn handle_task_fulfill(
    state: &mut OriginState,
    head: &RequestHead,
    data: &TaskFulfillData,
    now: i64,
) -> Vec<u8> {
    let task = match state.tasks.get(&data.id) {
        None if state.receipts.contains_key(&data.id) => {
            return crate::protocol::response("task.fulfill", &head.corr_id, 409, "conflict")
        }
        None => return crate::protocol::response("task.fulfill", &head.corr_id, 404, "not found"),
        Some(t) => t.clone(),
    };
    let promise_ok = state
        .promises
        .get(&data.id)
        .map(|p| p.is_pending() && p.timeout_at > now)
        .unwrap_or(false);
    if !promise_ok {
        return crate::protocol::response("task.fulfill", &head.corr_id, 409, "conflict");
    }
    let version = data.version.unwrap_or(-1);
    if task.state != "acquired" || task.version != version {
        return crate::protocol::response("task.fulfill", &head.corr_id, 409, "conflict");
    }

    if let Some(record) = crate::compensation::open_record(state, &data.id) {
        return crate::compensation::root_settlement_refusal(
            "task.fulfill",
            &head.corr_id,
            &record,
        );
    }

    // Validate the action before mutating any state, so a bad request cannot
    // leave the task fulfilled with its promise unsettled.
    let action = match &data.parsed_action {
        Some(a) => a.clone(),
        None => {
            return crate::protocol::response("task.fulfill", &head.corr_id, 400, "bad request");
        }
    };

    {
        let task = state.tasks.get_mut(&data.id).unwrap();
        task.state = "fulfilled".to_owned();
        task.ttl = None;
        task.pid = None;
        task.resumes = Vec::new();
        task.timeout_at = None;
    }
    state.task_acquired_at.remove(&data.id);
    purge_task_timeout(state, &data.id);

    let (_status, promise_id) = crate::promises::apply_promise_settle(state, &action, now);
    let p = state.promises[promise_id.as_ref().unwrap()].to_promise();
    events::emit(events::OperationalEvent::TaskSettled {
        outcome: SettlementOutcome::from_state(&action.state),
    });
    crate::protocol::response(
        "task.fulfill",
        &head.corr_id,
        200,
        serde_json::json!({"promise": p}),
    )
}

pub fn handle_task_fence(
    state: &mut OriginState,
    head: &RequestHead,
    data: &TaskFenceData,
    now: i64,
) -> Vec<u8> {
    let action_req = match &data.parsed_action_req {
        Some(r) => r.as_ref(),
        None => return crate::protocol::response("task.fence", &head.corr_id, 400, "bad request"),
    };
    if !action_req.head.origin.is_empty() && action_req.head.origin != state.origin {
        return crate::protocol::response("task.fence", &head.corr_id, 400, "bad request");
    }

    let task = match state.tasks.get(&data.id) {
        None => return crate::protocol::response("task.fence", &head.corr_id, 404, "not found"),
        Some(t) => t.clone(),
    };
    let promise_ok = state
        .promises
        .get(&data.id)
        .map(|p| p.is_pending() && p.timeout_at > now)
        .unwrap_or(false);
    if !promise_ok {
        return crate::protocol::response("task.fence", &head.corr_id, 409, "conflict");
    }
    let version = data.version.unwrap_or(-1);
    if task.state != "acquired" || task.version != version {
        return crate::protocol::response("task.fence", &head.corr_id, 409, "conflict");
    }

    let mut action_status: i32 = 200;
    let mut action_promise_id: Option<String> = None;
    let mut action_failure: Option<serde_json::Value> = None;
    let mut evicted_promise = None;
    let archived = data
        .parsed_create_action
        .as_ref()
        .map(|action| &action.id)
        .or(data.parsed_settle_action.as_ref().map(|action| &action.id))
        .and_then(|id| state.archives.promise(id))
        .cloned();

    match action_req.kind.as_str() {
        // An archived promise is settled, so both actions answer with it.
        "promise.create" | "promise.settle" if archived.is_some() => {
            action_promise_id = archived.map(|promise| promise.id);
        }
        "promise.create" => {
            if let Some(create_action) = &data.parsed_create_action {
                if crate::protocol::tags_timer_targeted(&create_action.tags) {
                    action_status = 400;
                    action_promise_id = None;
                } else if let Some(evicted) =
                    crate::retention::evicted_create(state, &create_action.id, &create_action.tags)
                {
                    match evicted {
                        Ok(promise) => evicted_promise = Some(promise),
                        Err(gone) => {
                            action_status = 410;
                            action_failure = Some(gone.into());
                        }
                    }
                } else {
                    let (fenced_parent, archived_run) =
                        if state.promises.contains_key(&create_action.id) {
                            (None, None)
                        } else {
                            (
                                crate::cancellation::canceled_parent(
                                    state,
                                    &create_action.id,
                                    &create_action.tags,
                                ),
                                crate::archive::archived_owner(
                                    state,
                                    &create_action.id,
                                    &create_action.tags,
                                ),
                            )
                        };
                    if let Some(parent) = fenced_parent {
                        action_status = 409;
                        action_failure = Some(crate::cancellation::parent_canceled_data(&parent));
                    } else if let Some(run) = archived_run {
                        action_status = 409;
                        action_failure = Some(crate::archive::run_archived_data(&run));
                    } else {
                        let (promise_id, child_task_id, created) =
                            crate::promises::apply_promise_create(state, create_action, now, now);
                        if created {
                            if let Some(ref tid) = child_task_id {
                                if state
                                    .tasks
                                    .get(tid)
                                    .map(|t| t.state == "pending")
                                    .unwrap_or(false)
                                    && !crate::promises::dispatch_deferred(state, tid, now)
                                {
                                    upsert_execute_msg(state, &promise_id);
                                }
                            }
                        }
                        action_status = 200;
                        action_promise_id = Some(promise_id);
                    }
                }
            }
        }
        "promise.settle" => {
            if let Some(settle_action) = &data.parsed_settle_action {
                let (status, pid) =
                    crate::promises::apply_promise_settle(state, settle_action, now);
                action_status = status;
                action_promise_id = pid;
                if status == 409 {
                    if let Some(record) = crate::compensation::open_record(state, &settle_action.id)
                    {
                        action_failure =
                            Some(crate::compensation::root_settlement_refusal_data(&record));
                    }
                }
            }
        }
        _ => {}
    }

    let action_promise = action_promise_id
        .as_ref()
        .and_then(|id| state.promise(id))
        .map(|sp| sp.to_promise())
        .or(evicted_promise);

    let inner_action = serde_json::json!({
        "kind": action_req.kind,
        "head": ResponseHead {
            corr_id: head.corr_id.clone(),
            status: action_status,
            version: VERSION.to_owned(),
        },
        "data": action_failure.unwrap_or_else(|| serde_json::json!({"promise": action_promise})),
    });
    let preload = preload_promises(state, &data.id);
    crate::protocol::response(
        "task.fence",
        &head.corr_id,
        200,
        serde_json::json!({"action": inner_action, "preload": preload}),
    )
}

pub fn handle_task_heartbeat(
    state: &mut OriginState,
    head: &RequestHead,
    data: &TaskHeartbeatData,
    now: i64,
) -> Vec<u8> {
    let items: Vec<_> = data
        .tasks
        .iter()
        .map(|i| (i.id.clone(), i.version))
        .collect();
    let notices = crate::cancellation::heartbeat_notices(state, &data.pid, &items, now);
    for (id, version) in items {
        // Skip items whose promise is missing, settled, or timed out.
        let promise_ok = state
            .promises
            .get(&id)
            .map(|p| p.is_pending() && p.timeout_at > now)
            .unwrap_or(false);
        if !promise_ok {
            continue;
        }
        let mut revoke = false;
        let mut ttl_to_arm = None;
        if let Some(task) = state.tasks.get(&id) {
            if task.state == "acquired"
                && task.version == version
                && task.pid.as_deref() == Some(data.pid.as_str())
            {
                if execution_deadline(state, &id).is_some_and(|deadline| now >= deadline) {
                    revoke = true;
                } else {
                    ttl_to_arm = task.ttl;
                }
            }
        }
        if revoke {
            release_acquisition_to_pending(
                state,
                &id,
                now,
                OwnershipLossReason::ExecutionLimitReached,
            );
        } else if let Some(ttl) = ttl_to_arm {
            arm_lease(state, &id, now, ttl);
        }
    }
    let mut body = serde_json::Map::new();
    if !notices.is_empty() {
        body.insert(
            "cancellations".to_owned(),
            serde_json::to_value(notices).unwrap_or(serde_json::Value::Null),
        );
    }
    crate::protocol::response(
        "task.heartbeat",
        &head.corr_id,
        200,
        serde_json::Value::Object(body),
    )
}

pub fn handle_task_timeout(
    state: &mut OriginState,
    _head: &RequestHead,
    data: &TaskTimeoutData,
    now: i64,
) -> Option<Vec<u8>> {
    let task = state.tasks.get(&data.id)?.clone();
    let armed_state = match data.timeout_type {
        crate::protocol::TASK_TIMEOUT_TYPE_RETRY => "pending",
        crate::protocol::TASK_TIMEOUT_TYPE_LEASE => "acquired",
        _ => return None,
    };
    if task.state != armed_state
        || task.version != data.version
        || task.timeout_at != Some(data.timeout_at)
    {
        return None;
    }
    // NOT BEFORE: an armed deadline is enforced by the machine, not trusted
    // from the broker. A delivery ahead of its deadline re-arms the timeout so
    // the task is not left without one.
    if data.timeout_at > now {
        append_task_timeout(state, &data.id, data.timeout_type);
        return None;
    }

    let lateness_ms = u64::try_from(now.saturating_sub(data.timeout_at)).unwrap_or(u64::MAX);
    if lateness_ms > 0 {
        let timer = match data.timeout_type {
            crate::protocol::TASK_TIMEOUT_TYPE_RETRY => TimerKind::TaskRetry,
            crate::protocol::TASK_TIMEOUT_TYPE_LEASE => TimerKind::TaskLease,
            _ => return None,
        };
        events::emit(events::OperationalEvent::TimerFiredLate { timer, lateness_ms });
    }

    match data.timeout_type {
        crate::protocol::TASK_TIMEOUT_TYPE_RETRY => {
            schedule_pending_offer(state, &data.id, now);
        }
        crate::protocol::TASK_TIMEOUT_TYPE_LEASE => {
            let reason =
                if execution_deadline(state, &data.id).is_some_and(|deadline| deadline <= now) {
                    OwnershipLossReason::ExecutionLimitReached
                } else {
                    OwnershipLossReason::LeaseExpired
                };
            release_acquisition_to_pending(state, &data.id, now, reason);
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::OutboxLease;

    fn claimed() -> Option<OutboxLease> {
        Some(OutboxLease {
            owner: 7,
            until: i64::MAX,
        })
    }

    fn timeout_ops(state: &OriginState) -> Vec<(&str, bool)> {
        state
            .timeouts
            .iter()
            .map(|t| (t.op.as_str(), t.lease.is_some()))
            .collect()
    }

    #[test]
    fn timeout_upsert_queues_behind_an_entry_being_published() {
        let mut state = OriginState::new("origin");
        purge_task_timeout(&mut state, "t1");
        state.timeouts[0].lease = claimed();
        state.tasks.insert(
            "t1".to_owned(),
            StoredTask {
                id: "t1".to_owned(),
                state: "pending".to_owned(),
                version: 1,
                resumes: Vec::new(),
                ttl: None,
                pid: None,
                timeout_at: Some(60_000),
                attempt: None,
                attempt_ended: false,
                attempt_count: None,
                policy_id: None,
                failure_class: None,
                next_retry_at: None,
                parked: None,
            },
        );

        append_task_timeout(&mut state, "t1", TASK_TIMEOUT_TYPE_RETRY);

        assert_eq!(
            timeout_ops(&state),
            vec![("purge", true), ("publish", false)]
        );
    }

    #[test]
    fn timeout_upsert_replaces_the_entry_queued_last() {
        let mut state = OriginState::new("origin");
        purge_task_timeout(&mut state, "t1");
        state.timeouts[0].lease = claimed();
        purge_task_timeout(&mut state, "t1");
        purge_task_timeout(&mut state, "t1");

        assert_eq!(timeout_ops(&state), vec![("purge", true), ("purge", false)]);
    }

    #[test]
    fn message_upsert_queues_behind_a_message_being_published() {
        let raw = |body: &str| RawValue::from_string(body.to_owned()).unwrap();
        let mut state = OriginState::new("origin");
        upsert_message(&mut state, "k", "nats://a", raw("1"));
        state.messages[0].lease = claimed();

        upsert_message(&mut state, "k", "nats://a", raw("2"));
        upsert_message(&mut state, "k", "nats://a", raw("3"));

        let queued: Vec<(&str, bool)> = state
            .messages
            .iter()
            .map(|m| (m.message.get(), m.lease.is_some()))
            .collect();
        assert_eq!(queued, vec![("1", true), ("3", false)]);
    }
}
