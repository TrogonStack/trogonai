//! Shared workload and measurement helpers for the resource-bounds tests.

pub mod live;
pub mod memory_blob;

use std::collections::HashMap;
use std::sync::Mutex;

use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{
    execute_request_with_io_and_limit, flush_outbox, ExecuteOptions, OutboxStatus, PipelineIo,
};
use durable_nats::protocol::{
    OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, TASK_RETRY_TTL, VERSION,
};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::store::{Cache, CacheEntry, OriginState, StoreError};
use serde_json::{json, Value};

pub const TARGET: &str = "nats://workers/resource-bounds";
pub const TASK_TTL_MS: i64 = 60_000;
pub const PROMISE_TIMEOUT_AT: i64 = 4_000_000_000_000;
pub const BASE_NOW_MS: i64 = 1_000_000;
pub const NOW_STEP_MS: i64 = 10_000;
pub const EXECUTION_LIMIT_MS: i64 = 300_000;
pub const WORKLOAD_ORIGINS: usize = 4;
pub const PLATEAU_CYCLES: usize = 4;

#[derive(Default)]
pub struct MemIo {
    store: Mutex<HashMap<String, (OriginState, u64)>>,
    pub messages: Mutex<Vec<OutgoingMessage>>,
    pub timeouts: Mutex<Vec<OutgoingTimeout>>,
}

impl MemIo {
    pub fn state(&self, origin: &str) -> OriginState {
        self.store
            .lock()
            .unwrap()
            .get(origin)
            .map(|(state, _)| state.clone())
            .unwrap_or_else(|| OriginState::new(origin))
    }
}

impl PipelineIo for MemIo {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        if cache.contains_key(origin) {
            return Ok(());
        }
        let entry = self
            .store
            .lock()
            .unwrap()
            .get(origin)
            .map(|(state, revision)| CacheEntry {
                state: state.clone(),
                revision: *revision,
            })
            .unwrap_or_else(|| CacheEntry {
                state: OriginState::new(origin),
                revision: 0,
            });
        cache.insert(origin.to_owned(), entry);
        Ok(())
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        let mut store = self.store.lock().unwrap();
        let current_revision = store
            .get(origin)
            .map(|(_, revision)| *revision)
            .unwrap_or(0);
        if current_revision != revision {
            return Err(StoreError::CasConflict);
        }
        let next_revision = revision + 1;
        store.insert(origin.to_owned(), (state.clone(), next_revision));
        cache.insert(
            origin.to_owned(),
            CacheEntry {
                state: state.clone(),
                revision: next_revision,
            },
        );
        Ok(next_revision)
    }

    async fn publish_messages(&self, messages: &[OutgoingMessage]) -> anyhow::Result<()> {
        self.messages
            .lock()
            .unwrap()
            .extend(messages.iter().cloned());
        Ok(())
    }

    async fn publish_timeouts(&self, timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        self.timeouts
            .lock()
            .unwrap()
            .extend(timeouts.iter().cloned());
        Ok(())
    }
}

pub fn request_for(origin: &str, kind: &str, corr_id: &str, data: Value) -> RawRequest {
    RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: corr_id.to_owned(),
            version: VERSION.to_owned(),
            origin: origin.to_owned(),
            debug_time: None,
        },
        data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
    }
}

pub fn task_create_req(origin: &str, id: &str, pid: &str, corr_id: &str) -> RawRequest {
    request_for(
        origin,
        "task.create",
        corr_id,
        json!({
            "pid": pid,
            "ttl": TASK_TTL_MS,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": format!("{corr_id}-action"), "version": VERSION},
                "data": {
                    "id": id,
                    "timeoutAt": PROMISE_TIMEOUT_AT,
                    "param": {},
                    "tags": {"workflow:target": TARGET},
                },
            },
        }),
    )
}

pub fn task_suspend_req(
    origin: &str,
    awaiter: &str,
    version: i32,
    awaited: &str,
    corr_id: &str,
) -> RawRequest {
    request_for(
        origin,
        "task.suspend",
        corr_id,
        json!({
            "id": awaiter,
            "version": version,
            "actions": [{
                "kind": "promise.register_callback",
                "head": {"corrId": format!("{corr_id}-callback"), "version": VERSION},
                "data": {"awaiter": awaiter, "awaited": awaited},
            }],
        }),
    )
}

pub fn task_acquire_req(origin: &str, id: &str, version: i32, corr_id: &str) -> RawRequest {
    request_for(
        origin,
        "task.acquire",
        corr_id,
        json!({
            "id": id,
            "version": version,
            "pid": "parent-worker",
            "ttl": TASK_TTL_MS,
        }),
    )
}

pub fn task_fulfill_req(
    origin: &str,
    id: &str,
    version: i32,
    value: &str,
    corr_id: &str,
) -> RawRequest {
    request_for(
        origin,
        "task.fulfill",
        corr_id,
        json!({
            "id": id,
            "version": version,
            "action": {
                "kind": "promise.settle",
                "head": {"corrId": format!("{corr_id}-settle"), "version": VERSION},
                "data": {
                    "id": id,
                    "state": "resolved",
                    "value": {"data": value},
                },
            },
        }),
    )
}

pub fn status_of(response: &Value) -> i64 {
    response["head"]["status"].as_i64().unwrap_or_default()
}

pub async fn execute_offline(
    io: &MemIo,
    cache: &mut Cache,
    request: &RawRequest,
    now: i64,
) -> Value {
    let clock = ServerClock::with_local_source(move || now);
    let recovery = OutboxRecovery::new();
    let response = execute_request_with_io_and_limit(
        io,
        None,
        cache,
        &request.head.origin,
        request,
        ExecuteOptions {
            now,
            headers: None,
            debug: false,
            publish_outbox: false,
            server_url: "",
            retry_ttl: TASK_RETRY_TTL,
            clock: &clock,
            recovery: &recovery,
        },
        Some(EXECUTION_LIMIT_MS),
    )
    .await
    .unwrap();
    response
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
        .unwrap_or(Value::Null)
}

pub async fn quiesce_offline(
    io: &MemIo,
    cache: &mut Cache,
    origin: &str,
    now: i64,
) -> anyhow::Result<()> {
    let clock = ServerClock::with_local_source(move || now);
    for _ in 0..8 {
        match flush_outbox(io, cache, origin, &clock).await {
            OutboxStatus::Empty => return Ok(()),
            OutboxStatus::Held => tokio::task::yield_now().await,
            OutboxStatus::Stalled => anyhow::bail!("outbox stalled for {origin}"),
        }
    }
    anyhow::bail!("outbox did not drain for {origin}")
}

pub fn parent_id(cycle: usize) -> String {
    format!("parent-{cycle:04}")
}

pub fn child_id(cycle: usize) -> String {
    format!("child-{cycle:04}")
}

pub fn cycle_now(cycle: usize) -> i64 {
    BASE_NOW_MS + (cycle as i64) * NOW_STEP_MS
}

/// One parent task suspends on a child promise, the child settles, and the
/// parent resumes and settles.
pub async fn run_cycle_offline(
    io: &MemIo,
    cache: &mut Cache,
    origin: &str,
    cycle: usize,
) -> anyhow::Result<()> {
    let parent = parent_id(cycle);
    let child = child_id(cycle);
    let now = cycle_now(cycle);

    let created_parent = execute_offline(
        io,
        cache,
        &task_create_req(
            origin,
            &parent,
            "parent-worker",
            &format!("p{cycle}-create"),
        ),
        now,
    )
    .await;
    assert_eq!(status_of(&created_parent), 200, "{created_parent}");
    assert_eq!(created_parent["data"]["task"]["state"], "acquired");
    assert_eq!(created_parent["data"]["task"]["version"], 1);
    assert!(cache[origin].state.task_acquired_at.contains_key(&parent));

    let created_child = execute_offline(
        io,
        cache,
        &task_create_req(origin, &child, "child-worker", &format!("c{cycle}-create")),
        now + 100,
    )
    .await;
    assert_eq!(status_of(&created_child), 200, "{created_child}");
    assert_eq!(created_child["data"]["task"]["state"], "acquired");
    assert!(cache[origin].state.task_acquired_at.contains_key(&child));

    let suspended = execute_offline(
        io,
        cache,
        &task_suspend_req(origin, &parent, 1, &child, &format!("p{cycle}-suspend")),
        now + 200,
    )
    .await;
    assert_eq!(status_of(&suspended), 200, "{suspended}");
    assert!(!cache[origin].state.task_acquired_at.contains_key(&parent));

    let settled_child = execute_offline(
        io,
        cache,
        &task_fulfill_req(
            origin,
            &child,
            1,
            "child-done",
            &format!("c{cycle}-fulfill"),
        ),
        now + 300,
    )
    .await;
    assert_eq!(status_of(&settled_child), 200, "{settled_child}");
    assert_eq!(settled_child["data"]["promise"]["state"], "resolved");
    assert!(!cache[origin].state.task_acquired_at.contains_key(&child));

    let acquired_parent = execute_offline(
        io,
        cache,
        &task_acquire_req(origin, &parent, 1, &format!("p{cycle}-acquire")),
        now + 400,
    )
    .await;
    assert_eq!(status_of(&acquired_parent), 200, "{acquired_parent}");
    assert_eq!(acquired_parent["data"]["task"]["version"], 2);
    assert_eq!(acquired_parent["data"]["task"]["state"], "acquired");
    assert!(cache[origin].state.task_acquired_at.contains_key(&parent));

    let settled_parent = execute_offline(
        io,
        cache,
        &task_fulfill_req(
            origin,
            &parent,
            2,
            "parent-done",
            &format!("p{cycle}-fulfill"),
        ),
        now + 500,
    )
    .await;
    assert_eq!(status_of(&settled_parent), 200, "{settled_parent}");
    assert_eq!(settled_parent["data"]["promise"]["state"], "resolved");
    assert!(!cache[origin].state.task_acquired_at.contains_key(&parent));
    Ok(())
}

pub async fn run_workload_offline(
    io: &MemIo,
    cache: &mut Cache,
    origin: &str,
    cycles: usize,
) -> anyhow::Result<()> {
    for cycle in 0..cycles {
        run_cycle_offline(io, cache, origin, cycle).await?;
    }
    quiesce_offline(io, cache, origin, cycle_now(cycles)).await
}

pub fn state_bytes(state: &OriginState) -> usize {
    serde_json::to_vec(state).unwrap().len()
}

pub fn active_task_counts(state: &OriginState) -> (usize, usize, usize) {
    let pending = state
        .tasks
        .values()
        .filter(|task| task.state == "pending")
        .count();
    let acquired = state
        .tasks
        .values()
        .filter(|task| task.state == "acquired")
        .count();
    let suspended = state
        .tasks
        .values()
        .filter(|task| task.state == "suspended")
        .count();
    (pending, acquired, suspended)
}
