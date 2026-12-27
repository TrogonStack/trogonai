use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

use crate::events::{self, SettlementOutcome, TimerKind};
use crate::protocol::{
    new_corr_id, OutgoingTimeout, PromiseCreateData, PromiseGetData, PromiseRegisterCallbackData,
    PromiseRegisterListenerData, PromiseSearchData, PromiseSearchResponseData, PromiseSettleData,
    PromiseTimeoutData, RequestHead, VERSION,
};
use crate::store::{OriginState, StoredPromise, StoredTask};
use crate::stream::{promise_timeout_subject, publish_subject};
use crate::tasks::{
    append_task_timeout, purge_task_timeout, schedule_pending_offer, upsert_execute_msg_at,
    upsert_unblock_msg, TASK_TIMEOUT_TYPE_RETRY,
};

#[derive(Serialize)]
pub struct PromiseData<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promise: Option<&'a crate::protocol::Promise>,
}

const INVENTORY_TOKEN_VERSION: u8 = 1;
const INVENTORY_TOKEN_TTL_MS: i64 = 5 * 60 * 1_000;

#[derive(Debug, Deserialize, Serialize)]
struct InventoryToken {
    version: u8,
    origin: String,
    reader: String,
    revision: u64,
    state: Option<String>,
    tags: BTreeMap<String, String>,
    limit: usize,
    count: usize,
    digest: String,
    expires_at: i64,
}

fn inventory_digest(
    origin: &str,
    state: Option<&str>,
    tags: &BTreeMap<String, String>,
    ids: &[&String],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(origin.as_bytes());
    hasher.update([0]);
    hasher.update(state.unwrap_or_default().as_bytes());
    hasher.update([0]);
    for (key, value) in tags {
        hasher.update(key.as_bytes());
        hasher.update([0]);
        hasher.update(value.as_bytes());
        hasher.update([0]);
    }
    for id in ids {
        hasher.update(id.as_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

fn encode_inventory_token(token: &InventoryToken) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(token).expect("inventory token is serializable"))
}

fn decode_inventory_token(value: &str) -> Option<InventoryToken> {
    let bytes = URL_SAFE_NO_PAD.decode(value).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Expires all pending promises whose timeout_at <= now.
/// Called before every handler invocation.
pub fn apply_timeouts(state: &mut OriginState, now: i64) {
    let mut due: Vec<(i64, String)> = state
        .promises
        .iter()
        .filter(|(_, sp)| sp.is_pending() && sp.timeout_at <= now)
        .map(|(id, sp)| (sp.timeout_at, id.clone()))
        .collect();

    due.sort();

    for (_, id) in due {
        let (new_state, timeout_at) = {
            let sp = state.promises.get(&id).unwrap();
            let ns = if sp.is_timer() {
                "resolved"
            } else {
                "rejected_timedout"
            };
            (ns.to_owned(), sp.timeout_at)
        };
        let value = crate::protocol::Value::default();
        let lateness_ms = u64::try_from(now.saturating_sub(timeout_at)).unwrap_or(u64::MAX);
        if lateness_ms > 0 {
            events::emit(events::OperationalEvent::TimerFiredLate {
                timer: TimerKind::PromiseTimeout,
                lateness_ms,
            });
        }
        // The settlement is backdated to the expiry instant, but downstream
        // resume arming must use the real clock.
        settle_promise(state, &id.clone(), &new_state, value, timeout_at, now);
        crate::compensation::interrupt_for_timeout(state, &id, timeout_at, now);
    }
}

/// Transitions a stored promise to new_state and fires all settlement side
/// effects. `settled_at` is the instant recorded on the promise (the expiry
/// instant on the timeout path, the request time otherwise); `now` is the
/// real clock used to arm woken awaiters' retry deadlines.
pub fn settle_promise(
    state: &mut OriginState,
    promise_id: &str,
    new_state: &str,
    value: crate::protocol::Value,
    settled_at: i64,
    now: i64,
) {
    let settlement_seq = match state.promises.get(promise_id) {
        Some(sp) if sp.is_pending() && sp.settlement_seq.is_none() => {
            Some(state.next_settlement_seq())
        }
        Some(_) => None,
        None => return,
    };
    {
        let sp = match state.promises.get_mut(promise_id) {
            Some(sp) => sp,
            None => return,
        };
        if let Some(seq) = settlement_seq {
            sp.settlement_seq = Some(seq);
        }
        sp.state = new_state.to_owned();
        sp.value = value;
        sp.settled_at = Some(settled_at);
    }
    events::emit(events::OperationalEvent::PromiseSettled {
        outcome: SettlementOutcome::from_state(new_state),
    });

    // Cancel the promise timeout schedule.
    purge_promise_timeout(state, promise_id);

    // EnqueueSettle: fulfill the task with the same id, regardless of whether
    // the promise carries a target.
    if let Some(task) = state.tasks.get_mut(promise_id) {
        if task.state != "fulfilled" {
            task.state = "fulfilled".to_owned();
            task.ttl = None;
            task.pid = None;
            task.timeout_at = None;
            task.parked = None;
            let task_id = task.id.clone();
            purge_task_timeout(state, &task_id);
            events::emit(events::OperationalEvent::TaskSettled {
                outcome: SettlementOutcome::from_state(new_state),
            });
        }
    }
    state.task_acquired_at.remove(promise_id);

    // Settlement scrub: remove the settled promise from every pending
    // promise's callback awaiter lists it registered as an awaiter of.
    let settled_id = promise_id.to_owned();
    let dep_ids: Vec<String> = state.callbacks.keys().cloned().collect();
    for dep_id in dep_ids {
        if let Some(awaiters) = state.callbacks.get_mut(&dep_id) {
            awaiters.retain(|aid| aid != &settled_id);
            if awaiters.is_empty() {
                state.callbacks.remove(&dep_id);
            }
        }
    }

    // Send(Unblock): upsert UnblockMsg for each listener address. The spec
    // enqueues unblocks before resumes at every settlement site.
    let listener_addrs: Vec<String> = state.listeners.get(promise_id).cloned().unwrap_or_default();
    for addr in &listener_addrs {
        upsert_unblock_msg(state, promise_id, addr);
    }
    state.listeners.remove(promise_id);

    // EnqueueResume: wake each awaiter task.
    let awaiter_ids: Vec<String> = state.callbacks.get(promise_id).cloned().unwrap_or_default();

    for awaiter_id in &awaiter_ids {
        if enqueue_resume(state, awaiter_id, promise_id, now) {
            schedule_pending_offer(state, awaiter_id, now);
        }
    }
    state.callbacks.remove(promise_id);
}

/// Records a settled awaited promise on an awaiter task: a suspended awaiter
/// wakes (resumes replaced by the trigger), an active one buffers the resume
/// deduplicated, a fulfilled one ignores it. Returns true when the awaiter
/// woke and needs an execute message plus a retry timeout.
fn enqueue_resume(state: &mut OriginState, awaiter_id: &str, awaited_id: &str, now: i64) -> bool {
    let retry_ttl = state.retry_ttl;
    let Some(task) = state.tasks.get_mut(awaiter_id) else {
        return false;
    };
    match task.state.as_str() {
        "suspended" => {
            task.state = "pending".to_owned();
            task.resumes = vec![awaited_id.to_owned()];
            task.timeout_at = Some(now + retry_ttl);
            true
        }
        "fulfilled" => false,
        _ => {
            if !task.resumes.iter().any(|r| r == awaited_id) {
                task.resumes.push(awaited_id.to_owned());
            }
            false
        }
    }
}

/// Registers a JetStream @at schedule for the promise's timeout.
pub fn append_promise_timeout(state: &mut OriginState, promise_id: &str) {
    let (timeout_at, origin) = {
        let sp = match state.promises.get(promise_id) {
            Some(sp) => sp,
            None => return,
        };
        (sp.timeout_at, state.origin.clone())
    };

    let subject = promise_timeout_subject(&origin, promise_id);
    let schedule_at = crate::protocol::schedule_at(timeout_at);
    let target = publish_subject(&origin);

    #[derive(Serialize)]
    struct PromiseTimeoutMsg<'a> {
        kind: &'a str,
        head: &'a crate::protocol::RequestHead,
        data: &'a PromiseTimeoutData,
    }

    let head = crate::protocol::RequestHead {
        corr_id: new_corr_id(),
        version: VERSION.to_owned(),
        origin: origin.clone(),
        debug_time: None,
    };
    let data = PromiseTimeoutData {
        id: promise_id.to_owned(),
        timeout_at,
    };
    let msg = PromiseTimeoutMsg {
        kind: "promise.timeout",
        head: &head,
        data: &data,
    };
    let Some(raw) = crate::protocol::to_raw_value(&msg) else {
        return;
    };

    let mut headers = HashMap::new();
    headers.insert(
        "Workflow-Reply-To".to_owned(),
        "workflow.internal.noreply".to_owned(),
    );

    crate::tasks::upsert_timeout(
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

/// Cancels any pending promise timeout schedule.
pub fn purge_promise_timeout(state: &mut OriginState, promise_id: &str) {
    crate::tasks::upsert_timeout(
        state,
        OutgoingTimeout {
            source: crate::protocol::TimeoutSource::Request,
            lease: None,
            op: "purge".to_owned(),
            subject: promise_timeout_subject(&state.origin, promise_id),
            schedule_at: String::new(),
            target: String::new(),
            headers: None,
            message: None,
        },
    );
}

// ---- Handlers ----

pub fn handle_promise_get(
    state: &OriginState,
    head: &RequestHead,
    data: &PromiseGetData,
    _now: i64,
) -> Vec<u8> {
    get_with_journal(state, head, data, 0)
}

const JOURNAL_REPLY_BYTES: usize = 128 * 1024;

pub(crate) fn get_with_journal(
    state: &OriginState,
    head: &RequestHead,
    data: &PromiseGetData,
    limit: u32,
) -> Vec<u8> {
    let Some(first) = state.promises.get(&data.id) else {
        return crate::retention::receipt_response(state, "promise.get", &head.corr_id, &data.id)
            .unwrap_or_else(|| {
                crate::protocol::response("promise.get", &head.corr_id, 404, "not found")
            });
    };
    let mut body = serde_json::json!({"promise": first.to_promise()});
    let ordinary = crate::protocol::response("promise.get", &head.corr_id, 200, &body);
    if limit <= 1 || ordinary.len() >= JOURNAL_REPLY_BYTES {
        return ordinary;
    }
    let (parent, separator, suffix) = if let Some((parent, suffix)) = data.id.rsplit_once('/') {
        (parent, '/', suffix)
    } else if let Some((parent, suffix)) = data.id.rsplit_once('.') {
        (parent, '.', suffix)
    } else {
        return ordinary;
    };
    let (detached, numeric) = suffix
        .strip_prefix('d')
        .map_or((false, suffix), |numeric| (true, numeric));
    let Ok(start) = numeric.parse::<u32>() else {
        return ordinary;
    };
    if parent.is_empty()
        || suffix
            != if detached {
                format!("d{start}")
            } else {
                start.to_string()
            }
    {
        return ordinary;
    }

    // Charge the enclosing field and each separator against the wire budget.
    // An oversized child is read as the first promise of the next request.
    let available = (JOURNAL_REPLY_BYTES - ordinary.len())
        .saturating_sub(br#","journalTail":[],"journalComplete":false"#.len());
    let mut scratch = vec![0u8; available];
    let mut remaining = scratch.as_mut_slice();
    let mut tail = Vec::new();
    let mut complete = false;
    for offset in 1..limit {
        let Some(index) = start.checked_add(offset) else {
            complete = true;
            break;
        };
        let normal_id = format!("{parent}{separator}{index}");
        let detached_id = format!("{parent}{separator}d{index}");
        let Some(child) = state
            .promises
            .get(if detached { &detached_id } else { &normal_id })
            .or_else(|| {
                state
                    .promises
                    .get(if detached { &normal_id } else { &detached_id })
            })
        else {
            complete = true;
            break;
        };
        if !tail.is_empty() {
            let Some(rest) = remaining.get_mut(1..) else {
                break;
            };
            remaining = rest;
        }
        if serde_json::to_writer(&mut remaining, child).is_err() {
            break;
        }
        tail.push(child.to_promise());
    }
    if tail.is_empty() {
        return ordinary;
    }
    body["journalTail"] = serde_json::json!(tail);
    body["journalComplete"] = serde_json::json!(complete);
    crate::protocol::response("promise.get", &head.corr_id, 200, body)
}

pub fn handle_promise_search(
    state: &OriginState,
    head: &RequestHead,
    data: &PromiseSearchData,
    now: i64,
) -> Vec<u8> {
    let limit = data
        .limit
        .unwrap_or(crate::protocol::SEARCH_LIMIT_DEFAULT)
        .min(crate::protocol::SEARCH_LIMIT_MAX) as usize;

    let mut ids: Vec<&String> = state
        .promises
        .iter()
        .filter(|(_, sp)| data.state.as_deref().map(|s| sp.state == s).unwrap_or(true))
        .filter(|(_, sp)| {
            data.tags
                .as_ref()
                .map(|filter| filter.iter().all(|(k, v)| sp.tags.get(k) == Some(v)))
                .unwrap_or(true)
        })
        .map(|(id, _)| id)
        .collect();
    ids.sort();

    let tags = data
        .tags
        .clone()
        .unwrap_or_default()
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    let digest = inventory_digest(state.origin.as_str(), data.state.as_deref(), &tags, &ids);
    let reader = if head.origin.is_empty() {
        state.origin.clone()
    } else {
        head.origin.clone()
    };
    let inventory_token = match data.inventory_token.as_deref() {
        Some(raw) => {
            let valid = decode_inventory_token(raw).is_some_and(|token| {
                token.version == INVENTORY_TOKEN_VERSION
                    && token.origin == state.origin
                    && token.reader == reader
                    && token.revision == state.revision
                    && token.state.as_deref() == data.state.as_deref()
                    && token.tags == tags
                    && token.limit == limit
                    && token.count == ids.len()
                    && token.digest == digest
                    && token.expires_at >= now
            });
            if !valid {
                return crate::protocol::response(
                    "promise.search",
                    &head.corr_id,
                    409,
                    "inventory token invalidated",
                );
            }
            raw.to_owned()
        }
        None => encode_inventory_token(&InventoryToken {
            version: INVENTORY_TOKEN_VERSION,
            origin: state.origin.clone(),
            reader,
            revision: state.revision,
            state: data.state.clone(),
            tags: tags.clone(),
            limit,
            count: ids.len(),
            digest,
            expires_at: now.saturating_add(INVENTORY_TOKEN_TTL_MS),
        }),
    };

    let start = match &data.cursor {
        None => 0,
        Some(cursor) if data.inventory_token.is_none() => {
            ids.partition_point(|id| id.as_str() <= cursor.as_str())
        }
        Some(cursor) if ids.iter().any(|id| id.as_str() == cursor) => {
            ids.partition_point(|id| id.as_str() <= cursor.as_str())
        }
        Some(_) => {
            return crate::protocol::response(
                "promise.search",
                &head.corr_id,
                400,
                "cursor is not part of the inventory",
            )
        }
    };
    let remaining = &ids[start..];
    let page: Vec<&String> = remaining.iter().take(limit).copied().collect();
    let next_cursor = if page.len() < remaining.len() {
        page.last().map(|id| (*id).clone())
    } else {
        None
    };
    let inventory_complete = next_cursor.is_none();

    let promises: Vec<crate::protocol::Promise> = page
        .iter()
        .map(|id| state.promises[*id].to_promise())
        .collect();

    crate::protocol::response(
        "promise.search",
        &head.corr_id,
        200,
        PromiseSearchResponseData {
            promises,
            cursor: next_cursor,
            inventory_token,
            inventory_revision: state.revision,
            inventory_count: ids.len(),
            inventory_complete,
        },
    )
}

/// Creates a new promise (idempotent).
/// Callers must reject a timer-targeted request (`tags_timer_targeted`)
/// before calling this, matching the spec's leading guard order; this
/// function assumes that check already passed.
/// Returns (stored_promise_id, stored_task_id_or_none, created).
pub fn apply_promise_create(
    state: &mut OriginState,
    data: &PromiseCreateData,
    created_at: i64,
    now: i64,
) -> (String, Option<String>, bool) {
    let promise_id = data.id.clone();

    if state.promises.contains_key(&promise_id) {
        let task_id = if state.tasks.contains_key(&promise_id) {
            Some(promise_id.clone())
        } else {
            None
        };
        return (promise_id, task_id, false);
    }

    let tags: HashMap<String, String> = data.tags.0.clone();
    // Clients use i64::MAX as the "never times out" sentinel; clamp to the
    // representable ceiling so downstream date math stays valid.
    let timeout_at = data
        .timeout_at
        .unwrap_or(0)
        .min(crate::protocol::MAX_TIMESTAMP_MS);

    let is_timer = tags
        .get(crate::protocol::TAG_TIMER)
        .map(|s| s == "true")
        .unwrap_or(false);
    let has_target = tags
        .get(crate::protocol::TAG_TARGET)
        .map(|s| !s.is_empty())
        .unwrap_or(false);

    if now < timeout_at {
        // Pending promise
        let sp = StoredPromise {
            id: promise_id.clone(),
            state: "pending".to_owned(),
            param: data.param.clone(),
            value: crate::protocol::Value::default(),
            tags: tags.clone(),
            timeout_at,
            created_at,
            settled_at: None,
            settlement_seq: None,
        };
        state.promises.insert(promise_id.clone(), sp);
        append_promise_timeout(state, &promise_id);

        if has_target {
            // workflow:delay holds an absolute epoch-ms instant; a future delay
            // defers the first dispatch by arming the retry timeout at that
            // instant instead of now, with no immediate execute message.
            let delay_at = tags
                .get(crate::protocol::TAG_DELAY)
                .and_then(|s| s.parse::<i64>().ok());
            let versioned = tags.contains_key(crate::protocol::TAG_FN_VERSION);
            let expires_at = match delay_at {
                Some(d) if d > now => d.min(crate::protocol::MAX_TIMESTAMP_MS),
                _ if versioned => now.saturating_add(crate::constants::VERSIONED_TASK_REOFFER_MS),
                _ => now + state.retry_ttl,
            };
            let st = StoredTask::pending(promise_id.clone(), Some(expires_at));
            state.tasks.insert(promise_id.clone(), st);
            append_task_timeout(state, &promise_id, TASK_TIMEOUT_TYPE_RETRY);
            return (promise_id.clone(), Some(promise_id), true);
        }
        return (promise_id, None, true);
    }

    // Immediately settled promise
    let new_state = if is_timer {
        "resolved"
    } else {
        "rejected_timedout"
    };
    let effective_created_at = created_at.min(timeout_at);
    let settlement_seq = state.next_settlement_seq();
    let sp = StoredPromise {
        id: promise_id.clone(),
        state: new_state.to_owned(),
        param: data.param.clone(),
        value: crate::protocol::Value::default(),
        tags: tags.clone(),
        timeout_at,
        created_at: effective_created_at,
        settled_at: Some(timeout_at),
        settlement_seq: Some(settlement_seq),
    };
    state.promises.insert(promise_id.clone(), sp);
    events::emit(events::OperationalEvent::PromiseSettled {
        outcome: SettlementOutcome::from_state(new_state),
    });

    if has_target {
        let st = StoredTask {
            id: promise_id.clone(),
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
        state.tasks.insert(promise_id.clone(), st);
        events::emit(events::OperationalEvent::TaskSettled {
            outcome: SettlementOutcome::from_state(new_state),
        });
        return (promise_id.clone(), Some(promise_id), true);
    }
    (promise_id, None, true)
}

/// True when the promise carries a workflow:delay instant still in the future,
/// meaning its task's first dispatch is deferred to the armed retry timeout.
pub fn dispatch_deferred(state: &OriginState, promise_id: &str, now: i64) -> bool {
    state
        .promises
        .get(promise_id)
        .and_then(|p| p.tags.get(crate::protocol::TAG_DELAY))
        .and_then(|s| s.parse::<i64>().ok())
        .map(|delay_at| delay_at > now)
        .unwrap_or(false)
}

/// Settles a pending promise. Returns (status, promise_id_or_none).
pub fn apply_promise_settle(
    state: &mut OriginState,
    data: &PromiseSettleData,
    now: i64,
) -> (i32, Option<String>) {
    if !state.promises.contains_key(&data.id) {
        return (404, None);
    }
    if state
        .promises
        .get(&data.id)
        .map(|p| p.is_settled())
        .unwrap_or(false)
    {
        return (200, Some(data.id.clone()));
    }
    if crate::compensation::open_record(state, &data.id).is_some() {
        return (409, Some(data.id.clone()));
    }
    settle_promise(state, &data.id, &data.state, data.value.clone(), now, now);
    (200, Some(data.id.clone()))
}

pub fn handle_promise_create(
    state: &mut OriginState,
    head: &RequestHead,
    data: &PromiseCreateData,
    now: i64,
) -> Vec<u8> {
    if let Err(error) = crate::protocol::validate_function_version_tag(&data.tags) {
        return crate::protocol::invalid_function_version_response(
            "promise.create",
            &head.corr_id,
            &error,
        );
    }
    if crate::protocol::tags_timer_targeted(&data.tags) {
        return crate::protocol::response("promise.create", &head.corr_id, 400, "bad request");
    }
    if !state.promises.contains_key(&data.id) {
        if let Some(evicted) = crate::retention::evicted_create(state, &data.id, &data.tags) {
            return match evicted {
                Ok(promise) => crate::protocol::response(
                    "promise.create",
                    &head.corr_id,
                    200,
                    serde_json::json!({"promise": promise}),
                ),
                Err(gone) => crate::protocol::response("promise.create", &head.corr_id, 410, gone),
            };
        }
        if let Some(parent) = crate::cancellation::canceled_parent(state, &data.id, &data.tags) {
            return crate::cancellation::parent_canceled_response(
                "promise.create",
                &head.corr_id,
                &parent,
            );
        }
        if let Some(run) = crate::archive::archived_owner(state, &data.id, &data.tags) {
            return crate::archive::run_archived_response("promise.create", &head.corr_id, &run);
        }
    }
    // Retained cron messages carry the occurrence time in the legacy debug field.
    // Only the creation record is backdated. Expiry and lease decisions use now.
    let created_at = head
        .debug_time
        .filter(|time| (0..=now).contains(time))
        .filter(|_| {
            use crate::protocol::{TAG_BRANCH, TAG_PARENT, TAG_PREFIX, TAG_SCHEDULE};
            data.tags.get(TAG_SCHEDULE).is_some_and(|id| !id.is_empty())
                && [TAG_BRANCH, TAG_PARENT, TAG_PREFIX]
                    .iter()
                    .all(|key| data.tags.get(*key) == Some(&data.id))
        })
        .unwrap_or(now);
    let (promise_id, task_id, created) = apply_promise_create(state, data, created_at, now);
    if created {
        if let Some(ref tid) = task_id {
            if state
                .tasks
                .get(tid)
                .map(|t| t.state == "pending")
                .unwrap_or(false)
                && !dispatch_deferred(state, tid, now)
            {
                upsert_execute_msg_at(state, &promise_id, now);
            }
        }
    }
    let p = state.promises[&promise_id].to_promise();
    crate::protocol::response(
        "promise.create",
        &head.corr_id,
        200,
        serde_json::json!({"promise": p}),
    )
}

pub fn handle_promise_settle(
    state: &mut OriginState,
    head: &RequestHead,
    data: &PromiseSettleData,
    now: i64,
) -> Vec<u8> {
    let (status, promise_id) = apply_promise_settle(state, data, now);
    if status == 404 {
        if let Some(resp) =
            crate::retention::receipt_response(state, "promise.settle", &head.corr_id, &data.id)
        {
            return resp;
        }
        return crate::protocol::response("promise.settle", &head.corr_id, 404, "not found");
    }
    if status == 409 {
        if let Some(record) = crate::compensation::open_record(state, &data.id) {
            return crate::compensation::root_settlement_refusal(
                "promise.settle",
                &head.corr_id,
                &record,
            );
        }
        return crate::protocol::response("promise.settle", &head.corr_id, 409, "conflict");
    }
    let p = state.promises[promise_id.as_ref().unwrap()].to_promise();
    crate::protocol::response(
        "promise.settle",
        &head.corr_id,
        200,
        serde_json::json!({"promise": p}),
    )
}

pub fn handle_promise_register_callback(
    state: &mut OriginState,
    head: &RequestHead,
    data: &PromiseRegisterCallbackData,
    now: i64,
) -> Vec<u8> {
    let Some(awaited) = state.promise(&data.awaited).cloned() else {
        return crate::protocol::response(
            "promise.register_callback",
            &head.corr_id,
            404,
            "awaited not found",
        );
    };

    if !state.promises.contains_key(&data.awaiter) {
        return crate::protocol::response(
            "promise.register_callback",
            &head.corr_id,
            422,
            "awaiter not found",
        );
    }
    if !state.promises[&data.awaiter].has_target() {
        return crate::protocol::response(
            "promise.register_callback",
            &head.corr_id,
            422,
            "awaiter has no target",
        );
    }
    if !awaited.is_external() {
        return crate::protocol::response(
            "promise.register_callback",
            &head.corr_id,
            422,
            "awaited promise is not external",
        );
    }

    let p = awaited.to_promise();
    if awaited.is_pending() {
        let awaiter_is_pending = state.promises[&data.awaiter].is_pending();
        if awaiter_is_pending {
            let awaiters = state.callbacks.entry(data.awaited.clone()).or_default();
            if !awaiters.contains(&data.awaiter) {
                awaiters.push(data.awaiter.clone());
            }
        }
        return crate::protocol::response(
            "promise.register_callback",
            &head.corr_id,
            200,
            serde_json::json!({"promise": p}),
        );
    }

    // Awaited already settled: fire EnqueueResume immediately. A suspended
    // awaiter must also get a retry timeout and execute message, otherwise it
    // transitions to pending with nothing scheduled to ever run it again.
    if enqueue_resume(state, &data.awaiter, &data.awaited, now) {
        schedule_pending_offer(state, &data.awaiter, now);
    }
    crate::protocol::response(
        "promise.register_callback",
        &head.corr_id,
        200,
        serde_json::json!({"promise": p}),
    )
}

pub fn handle_promise_register_listener(
    state: &mut OriginState,
    head: &RequestHead,
    data: &PromiseRegisterListenerData,
    _now: i64,
) -> Vec<u8> {
    let Some(awaited) = state.promise(&data.awaited).cloned() else {
        return crate::protocol::response(
            "promise.register_listener",
            &head.corr_id,
            404,
            "not found",
        );
    };
    if !awaited.is_external() {
        return crate::protocol::response(
            "promise.register_listener",
            &head.corr_id,
            422,
            "awaited promise is not external",
        );
    }
    if awaited.is_pending() {
        let listeners = state.listeners.entry(data.awaited.clone()).or_default();
        if !listeners.contains(&data.address) {
            listeners.push(data.address.clone());
        }
    }
    let p = awaited.to_promise();
    crate::protocol::response(
        "promise.register_listener",
        &head.corr_id,
        200,
        serde_json::json!({"promise": p}),
    )
}
