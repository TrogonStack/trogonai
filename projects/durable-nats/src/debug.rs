use serde::Serialize;
use serde_json::value::RawValue;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::protocol::{
    new_corr_id, DebugTickData, Promise, PromiseTimeoutData, RequestHead, Schedule,
    ScheduleTimeoutData, Task, TaskTimeoutData, VERSION,
};
use crate::state_blob::{BlobKv, NatsBlobKv};
use crate::store::{load_state_direct, save_state, CacheEntry, OriginState};
use crate::stream::{DEBUG_KEY, STREAM_NAME};

/// Whether debug mode is deferring outbox publishing, shared by every
/// transport of one process.
#[derive(Clone, Default)]
pub struct DebugMode(Arc<AtomicBool>);

impl DebugMode {
    pub fn is_active(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn set(&self, active: bool) {
        self.0.store(active, Ordering::SeqCst);
    }
}

// ---- Snap response types ----

#[derive(Serialize)]
struct PromiseSnap {
    #[serde(flatten)]
    promise: Promise,
    origin: String,
}

#[derive(Serialize)]
struct PromiseTimeoutSnap {
    id: String,
    timeout: i64,
    origin: String,
}

#[derive(Serialize)]
struct CallbackSnap {
    awaited: String,
    awaiter: String,
    origin: String,
}

#[derive(Serialize)]
struct ListenerSnap {
    id: String,
    address: String,
    origin: String,
}

#[derive(Serialize)]
struct TaskSnap {
    #[serde(flatten)]
    task: Task,
    origin: String,
}

#[derive(Serialize)]
struct TaskTimeoutSnap {
    id: String,
    #[serde(rename = "type")]
    timeout_type: i32,
    timeout: i64,
    origin: String,
}

#[derive(Serialize)]
struct ScheduleSnap {
    #[serde(flatten)]
    schedule: Schedule,
    origin: String,
}

#[derive(Serialize)]
struct ScheduleTimeoutSnap {
    id: String,
    timeout: i64,
    origin: String,
}

#[derive(Serialize)]
struct MessageSnap {
    address: String,
    message: Box<RawValue>,
}

#[derive(Serialize)]
struct DebugSnapData {
    promises: Vec<PromiseSnap>,
    #[serde(rename = "promiseTimeouts")]
    promise_timeouts: Vec<PromiseTimeoutSnap>,
    callbacks: Vec<CallbackSnap>,
    listeners: Vec<ListenerSnap>,
    tasks: Vec<TaskSnap>,
    #[serde(rename = "taskTimeouts")]
    task_timeouts: Vec<TaskTimeoutSnap>,
    schedules: Vec<ScheduleSnap>,
    #[serde(rename = "scheduleTimeouts")]
    schedule_timeouts: Vec<ScheduleTimeoutSnap>,
    messages: Vec<MessageSnap>,
}

// ---- Helper to collect KV keys ----

async fn collect_kv_keys(kv: &async_nats::jetstream::kv::Store) -> Result<Vec<String>, String> {
    use futures::StreamExt;
    match kv.keys().await {
        Ok(keys_stream) => {
            let items: Vec<Result<String, _>> = keys_stream.collect().await;
            Ok(items.into_iter().filter_map(|r| r.ok()).collect())
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("no keys") || msg.contains("not found") {
                Ok(Vec::new())
            } else {
                Err(msg)
            }
        }
    }
}

// ---- Handlers ----

pub async fn handle_debug_start(
    kv: &async_nats::jetstream::kv::Store,
    head: &RequestHead,
) -> Vec<u8> {
    match kv.put(DEBUG_KEY, bytes::Bytes::from("1")).await {
        Ok(_) => {
            crate::protocol::response("debug.start", &head.corr_id, 200, serde_json::json!({}))
        }
        Err(e) => {
            crate::protocol::response("debug.start", &head.corr_id, 500, format!("kv put: {}", e))
        }
    }
}

pub async fn handle_debug_stop(
    kv: &async_nats::jetstream::kv::Store,
    head: &RequestHead,
) -> Vec<u8> {
    match kv.delete(DEBUG_KEY).await {
        Ok(_) => crate::protocol::response("debug.stop", &head.corr_id, 200, serde_json::json!({})),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("not found") || msg.contains("key not found") {
                crate::protocol::response("debug.stop", &head.corr_id, 200, serde_json::json!({}))
            } else {
                crate::protocol::response(
                    "debug.stop",
                    &head.corr_id,
                    500,
                    format!("kv delete: {}", e),
                )
            }
        }
    }
}

pub async fn handle_debug_reset(
    js: &async_nats::jetstream::Context,
    kv: &async_nats::jetstream::kv::Store,
    head: &RequestHead,
) -> Vec<u8> {
    // Purge scheduled timeout messages from the stream so they don't fire
    // after reset. Use a subject filter to avoid affecting the requests
    // consumer's delivery pointer. Scoped to the timeouts subtree; a
    // subject-filtered purge is more targeted than a full-stream purge and
    // equally correct for the reset use case.
    let stream = match js.get_stream(STREAM_NAME).await {
        Ok(s) => s,
        Err(e) => {
            return crate::protocol::response(
                "debug.reset",
                &head.corr_id,
                500,
                format!("purge stream: {}", e),
            )
        }
    };
    if let Err(e) = stream.purge().filter("workflow.timeouts.>").await {
        return crate::protocol::response(
            "debug.reset",
            &head.corr_id,
            500,
            format!("purge stream: {}", e),
        );
    }

    let keys = match collect_kv_keys(kv).await {
        Ok(k) => k,
        Err(e) => {
            return crate::protocol::response(
                "debug.reset",
                &head.corr_id,
                500,
                format!("kv keys: {}", e),
            )
        }
    };

    for key in keys {
        if crate::constants::is_reserved_key(&key) {
            continue;
        }
        if let Err(e) = kv.purge(&key).await {
            return crate::protocol::response(
                "debug.reset",
                &head.corr_id,
                500,
                format!("kv purge {}: {}", key, e),
            );
        }
    }
    crate::protocol::response("debug.reset", &head.corr_id, 200, serde_json::json!({}))
}

pub async fn handle_debug_tick(
    kv: &async_nats::jetstream::kv::Store,
    head: &RequestHead,
    data: &DebugTickData,
) -> Vec<u8> {
    let keys = match collect_kv_keys(kv).await {
        Ok(k) => k,
        Err(e) => {
            return crate::protocol::response(
                "debug.tick",
                &head.corr_id,
                500,
                format!("kv keys: {}", e),
            )
        }
    };

    for key in keys {
        if crate::constants::is_reserved_key(&key) {
            continue;
        }
        if let Err(e) = tick_origin(kv, &key, data.time).await {
            return crate::protocol::response(
                "debug.tick",
                &head.corr_id,
                500,
                format!("tick {}: {}", key, e),
            );
        }
    }

    // Actions are vestigial; return empty array.
    crate::protocol::response("debug.tick", &head.corr_id, 200, serde_json::json!([]))
}

async fn tick_origin(
    kv: &async_nats::jetstream::kv::Store,
    key: &str,
    t: i64,
) -> anyhow::Result<()> {
    let io = NatsBlobKv { kv };
    let mut schedule_batch = crate::schedules::CATCH_UP_BATCH_SIZE;
    for _ in 0..crate::constants::MAX_CAS_RETRIES {
        let entry = match io.entry(key).await {
            Ok(None) => return Ok(()),
            Ok(Some(e)) => e,
            Err(e) => return Err(anyhow::anyhow!("kv get: {}", e)),
        };

        // Tombstones (post debug.reset) carry an empty payload; there is
        // nothing to tick and deserializing would abort the whole tick.
        if entry.deleted || entry.value.is_empty() {
            return Ok(());
        }

        let Some((mut state, loaded_revision)) = crate::store::load_state_at_key(kv, key).await?
        else {
            return Ok(());
        };
        if loaded_revision != entry.revision {
            continue;
        }
        // #[serde(skip)] defaults retry_ttl to 0; dispatch_debug below runs
        // promise/task timeout handlers that compute retry timeouts from it.
        state.retry_ttl = crate::protocol::TASK_RETRY_TTL;

        // Promise timeouts: one Dispatch call fires applyTimeouts.
        let due_promise = state
            .promises
            .iter()
            .find(|(_, sp)| sp.is_pending() && sp.timeout_at <= t)
            .map(|(id, sp)| (id.clone(), sp.timeout_at));

        if let Some((first_id, first_timeout_at)) = due_promise {
            let req_data = serde_json::to_vec(&PromiseTimeoutData {
                id: first_id,
                timeout_at: first_timeout_at,
            })?;
            let req = crate::protocol::RawRequest {
                kind: "promise.timeout".to_owned(),
                head: RequestHead {
                    corr_id: new_corr_id(),
                    version: VERSION.to_owned(),
                    origin: state.origin.clone(),
                    debug_time: None,
                },
                data: RawValue::from_string(String::from_utf8_lossy(&req_data).into_owned())?,
            };
            crate::handler::dispatch_debug(&mut state, &req, None, kv, t, true);
        }

        // Task timeouts
        let due_tasks: Vec<_> = state
            .tasks
            .iter()
            .filter(|(_, task)| {
                task.timeout_at.map(|ta| ta <= t).unwrap_or(false)
                    && (task.state == "pending" || task.state == "acquired")
            })
            .map(|(id, task)| {
                let timeout_type = if task.state == "pending" {
                    crate::protocol::TASK_TIMEOUT_TYPE_RETRY
                } else {
                    crate::protocol::TASK_TIMEOUT_TYPE_LEASE
                };
                (
                    id.clone(),
                    task.version,
                    timeout_type,
                    task.timeout_at.unwrap_or(0),
                )
            })
            .collect();

        for (id, version, timeout_type, timeout_at) in due_tasks {
            let req_data = serde_json::to_vec(&TaskTimeoutData {
                id: id.clone(),
                version,
                timeout_type,
                timeout_at,
            })?;
            let req = crate::protocol::RawRequest {
                kind: "task.timeout".to_owned(),
                head: RequestHead {
                    corr_id: new_corr_id(),
                    version: VERSION.to_owned(),
                    origin: state.origin.clone(),
                    debug_time: None,
                },
                data: RawValue::from_string(String::from_utf8_lossy(&req_data).into_owned())?,
            };
            crate::handler::dispatch_debug(&mut state, &req, None, kv, t, true);
        }

        // Debug mode retains worker notifications until the next snapshot.
        // Keep them ahead of new deliveries without blocking bounded catch-up.
        let mut msgs_snapshot = std::mem::take(&mut state.messages);
        let schedule_ids: Vec<String> = state.schedules.keys().cloned().collect();
        for sid in schedule_ids {
            let token = match state.schedules.get(&sid) {
                Some(ss) if ss.next_run_at <= t => ss.token.clone(),
                _ => continue,
            };
            let req_data = serde_json::to_vec(&ScheduleTimeoutData {
                id: sid.clone(),
                token,
            })?;
            let req = crate::protocol::RawRequest {
                kind: "schedule.timeout".to_owned(),
                head: RequestHead {
                    corr_id: new_corr_id(),
                    version: VERSION.to_owned(),
                    origin: state.origin.clone(),
                    debug_time: None,
                },
                data: RawValue::from_string(String::from_utf8_lossy(&req_data).into_owned())?,
            };
            let _ = crate::handler::dispatch_with_schedule_limit(
                &mut state,
                &req,
                None,
                None,
                t,
                true,
                schedule_batch,
            );
        }

        // Flush confirmed-publish messages synchronously.
        msgs_snapshot.append(&mut state.messages);
        let mut remaining = Vec::new();
        for msg in msgs_snapshot {
            if !msg.confirm {
                remaining.push(msg);
                continue;
            }
            let raw: crate::protocol::RawRequest =
                match serde_json::from_slice(msg.message.get().as_bytes()) {
                    Ok(r) => r,
                    Err(_) => {
                        remaining.push(msg);
                        continue;
                    }
                };
            if raw.head.origin == state.origin {
                crate::handler::dispatch_debug(&mut state, &raw, None, kv, t, true);
            } else if let Err(e) = apply_to_origin_kv(kv, raw, t).await {
                return Err(anyhow::anyhow!("apply message: {}", e));
            }
        }
        remaining.append(&mut state.messages);
        state.messages = remaining;

        let mut tmp_cache = HashMap::new();
        tmp_cache.insert(
            state.origin.clone(),
            CacheEntry {
                state: state.clone(),
                revision: entry.revision,
            },
        );
        match save_state(
            kv,
            &mut tmp_cache,
            &state.origin.clone(),
            &state,
            entry.revision,
        )
        .await
        {
            Ok(_) => return Ok(()),
            Err(crate::store::StoreError::CasConflict) => continue,
            Err(crate::store::StoreError::PayloadTooLarge { .. }) if schedule_batch > 1 => {
                schedule_batch /= 2;
                continue;
            }
            Err(e) => return Err(anyhow::anyhow!("{}", e)),
        }
    }
    Err(anyhow::anyhow!("cas conflict"))
}

async fn apply_to_origin_kv(
    kv: &async_nats::jetstream::kv::Store,
    req: crate::protocol::RawRequest,
    now: i64,
) -> anyhow::Result<()> {
    let origin = req.head.origin.clone();
    if origin.is_empty() {
        return Err(anyhow::anyhow!("message has no origin"));
    }

    for _ in 0..crate::constants::MAX_CAS_RETRIES {
        // Both branches already yield the default retry_ttl (load_state_direct
        // injects it, OriginState::new initializes it); this debug path has no
        // configured server retry_ttl plumbed in, so it uses the default.
        let (mut state, revision) = match load_state_direct(kv, &origin).await? {
            Some(pair) => pair,
            None => (OriginState::new(&origin), 0),
        };
        crate::handler::dispatch_debug(&mut state, &req, None, kv, now, true);
        let mut tmp_cache = HashMap::new();
        match save_state(kv, &mut tmp_cache, &origin, &state, revision).await {
            Ok(_) => return Ok(()),
            Err(crate::store::StoreError::CasConflict) => continue,
            Err(e) => return Err(anyhow::anyhow!("{}", e)),
        }
    }
    Err(anyhow::anyhow!("cas conflict"))
}

pub async fn handle_debug_snap(
    kv: &async_nats::jetstream::kv::Store,
    head: &RequestHead,
) -> Vec<u8> {
    let keys = match collect_kv_keys(kv).await {
        Ok(k) => k,
        Err(e) => {
            return crate::protocol::response(
                "debug.snap",
                &head.corr_id,
                500,
                format!("kv keys: {}", e),
            )
        }
    };

    let mut snap = DebugSnapData {
        promises: Vec::new(),
        promise_timeouts: Vec::new(),
        callbacks: Vec::new(),
        listeners: Vec::new(),
        tasks: Vec::new(),
        task_timeouts: Vec::new(),
        schedules: Vec::new(),
        schedule_timeouts: Vec::new(),
        messages: Vec::new(),
    };

    for key in keys {
        if crate::constants::is_reserved_key(&key) {
            continue;
        }
        let state: OriginState = match crate::store::load_state_at_key(kv, &key).await {
            Ok(Some((state, _))) => state,
            Err(_) => continue,
            Ok(None) => continue,
        };
        let origin = state.origin.clone();

        for sp in state.promises.values() {
            snap.promises.push(PromiseSnap {
                promise: sp.to_promise(),
                origin: origin.clone(),
            });
        }

        for (awaited, awaiters) in &state.callbacks {
            for awaiter in awaiters {
                snap.callbacks.push(CallbackSnap {
                    awaited: awaited.clone(),
                    awaiter: awaiter.clone(),
                    origin: origin.clone(),
                });
            }
        }

        for (promise_id, addrs) in &state.listeners {
            for addr in addrs {
                snap.listeners.push(ListenerSnap {
                    id: promise_id.clone(),
                    address: addr.clone(),
                    origin: origin.clone(),
                });
            }
        }

        for st in state.tasks.values() {
            snap.tasks.push(TaskSnap {
                task: st.to_task(),
                origin: origin.clone(),
            });
        }

        for ss in state.schedules.values() {
            snap.schedules.push(ScheduleSnap {
                schedule: ss.to_schedule(),
                origin: origin.clone(),
            });
        }

        for to in &state.timeouts {
            if to.op != "publish" {
                continue;
            }
            let msg_bytes = match &to.message {
                Some(m) => m.get().as_bytes(),
                None => continue,
            };
            if to.subject.starts_with("workflow.timeouts.promise.") {
                #[derive(serde::Deserialize)]
                struct W {
                    data: PromiseTimeoutData,
                }
                if let Ok(w) = serde_json::from_slice::<W>(msg_bytes) {
                    snap.promise_timeouts.push(PromiseTimeoutSnap {
                        id: w.data.id,
                        timeout: w.data.timeout_at,
                        origin: origin.clone(),
                    });
                }
            } else if to.subject.starts_with("workflow.timeouts.task.") {
                #[derive(serde::Deserialize)]
                struct W {
                    data: TaskTimeoutData,
                }
                if let Ok(w) = serde_json::from_slice::<W>(msg_bytes) {
                    snap.task_timeouts.push(TaskTimeoutSnap {
                        id: w.data.id,
                        timeout_type: w.data.timeout_type,
                        timeout: w.data.timeout_at,
                        origin: origin.clone(),
                    });
                }
            } else if to.subject.starts_with("workflow.timeouts.schedule.") {
                #[derive(serde::Deserialize)]
                struct W {
                    data: ScheduleTimeoutData,
                }
                if let Ok(w) = serde_json::from_slice::<W>(msg_bytes) {
                    if let Some(ss) = state.schedules.get(&w.data.id) {
                        snap.schedule_timeouts.push(ScheduleTimeoutSnap {
                            id: w.data.id,
                            timeout: ss.next_run_at,
                            origin: origin.clone(),
                        });
                    }
                }
            }
        }

        for msg in &state.messages {
            snap.messages.push(MessageSnap {
                address: msg.address.clone(),
                message: msg.message.clone(),
            });
        }
    }

    crate::protocol::response("debug.snap", &head.corr_id, 200, snap)
}
