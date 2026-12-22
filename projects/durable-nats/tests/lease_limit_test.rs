//! Execution-limit coverage for task ownership.
//!
//! The deterministic tests drive the shared request pipeline with protocol
//! envelopes and an in-memory CAS store. The ignored live test exercises the
//! same contract through the real NATS transport across an engine restart.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{execute_request_with_io_and_limit, ExecuteOptions, PipelineIo};
use durable_nats::protocol::{
    OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, TASK_RETRY_TTL,
    TASK_TIMEOUT_TYPE_LEASE, VERSION,
};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::store::{Cache, CacheEntry, OriginState, StoreError};
use serde_json::{json, Value};

const ORIGIN: &str = "lease-limit-origin";
const TARGET: &str = "nats://workers/main";
const LIMIT_MS: i64 = 5_000;
const TTL_MS: i64 = 1_000;

#[derive(Default)]
struct MemIo {
    store: Mutex<HashMap<String, (OriginState, u64)>>,
    messages: Mutex<Vec<OutgoingMessage>>,
    timeouts: Mutex<Vec<OutgoingTimeout>>,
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

fn request_for(origin: &str, kind: &str, corr_id: &str, data: Value) -> RawRequest {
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

fn task_create_req(id: &str, pid: &str, ttl: i64) -> RawRequest {
    request_for(
        ORIGIN,
        "task.create",
        "create-task",
        json!({
            "pid": pid,
            "ttl": ttl,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "create-action", "version": VERSION},
                "data": {
                    "id": id,
                    "timeoutAt": 600_000,
                    "param": {},
                    "tags": {"workflow:target": TARGET},
                },
            },
        }),
    )
}

fn task_acquire_req(id: &str, version: i32, pid: &str, ttl: i64) -> RawRequest {
    request_for(
        ORIGIN,
        "task.acquire",
        "acquire-task",
        json!({"id": id, "version": version, "pid": pid, "ttl": ttl}),
    )
}

fn task_heartbeat_req(id: &str, version: i32, pid: &str) -> RawRequest {
    request_for(
        ORIGIN,
        "task.heartbeat",
        "heartbeat-task",
        json!({"pid": pid, "tasks": [{"id": id, "version": version}]}),
    )
}

fn task_fulfill_req(id: &str, version: i32, value: &str) -> RawRequest {
    request_for(
        ORIGIN,
        "task.fulfill",
        "fulfill-task",
        json!({
            "id": id,
            "version": version,
            "action": {
                "kind": "promise.settle",
                "head": {"corrId": "settle-action", "version": VERSION},
                "data": {
                    "id": id,
                    "state": "resolved",
                    "value": {"data": value},
                },
            },
        }),
    )
}

fn task_timeout_req(id: &str, version: i32, timeout_at: i64) -> RawRequest {
    request_for(
        ORIGIN,
        "task.timeout",
        "timeout-task",
        json!({
            "id": id,
            "version": version,
            "type": TASK_TIMEOUT_TYPE_LEASE,
            "timeoutAt": timeout_at,
        }),
    )
}

fn run_inspect_req(id: &str) -> RawRequest {
    request_for(ORIGIN, "run.inspect", "inspect-run", json!({"id": id}))
}

fn marker_create_req(root: &str) -> RawRequest {
    request_for(
        ORIGIN,
        "promise.create",
        "create-marker",
        json!({
            "id": format!("{root}/inflight/0"),
            "timeoutAt": 600_000,
            "param": {},
            "tags": {"workflow:marker": "inflight"},
        }),
    )
}

async fn execute(
    io: &MemIo,
    cache: &mut Cache,
    req: &RawRequest,
    now: i64,
    limit: Option<i64>,
) -> Option<Value> {
    let clock = ServerClock::process();
    let recovery = OutboxRecovery::new();
    let response = execute_request_with_io_and_limit(
        io,
        None,
        cache,
        ORIGIN,
        req,
        ExecuteOptions {
            now,
            headers: None,
            debug: false,
            publish_outbox: true,
            server_url: "",
            retry_ttl: TASK_RETRY_TTL,
            clock: &clock,
            recovery: &recovery,
        },
        limit,
    )
    .await
    .unwrap();
    response.map(|bytes| serde_json::from_slice(&bytes).unwrap())
}

fn status_of(response: &Value) -> i64 {
    response["head"]["status"].as_i64().unwrap()
}

async fn create_acquired(
    io: &MemIo,
    cache: &mut Cache,
    id: &str,
    pid: &str,
    ttl: i64,
    now: i64,
    limit: Option<i64>,
) -> i32 {
    let response = execute(io, cache, &task_create_req(id, pid, ttl), now, limit)
        .await
        .unwrap();
    assert_eq!(status_of(&response), 200, "{response}");
    assert_eq!(response["data"]["task"]["state"], "acquired");
    response["data"]["task"]["version"].as_i64().unwrap() as i32
}

#[tokio::test]
async fn healthy_slow_step_heartbeats_keep_ownership_until_settle() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let version = create_acquired(
        &io,
        &mut cache,
        "healthy",
        "worker-1",
        TTL_MS,
        1_000,
        Some(60_000),
    )
    .await;

    for now in [
        2_000, 3_000, 4_000, 5_000, 6_000, 7_000, 8_000, 9_000, 10_000,
    ] {
        let heartbeat = execute(
            &io,
            &mut cache,
            &task_heartbeat_req("healthy", version, "worker-1"),
            now,
            Some(60_000),
        )
        .await
        .unwrap();
        assert_eq!(status_of(&heartbeat), 200, "{heartbeat}");
        assert_eq!(heartbeat["data"], json!({}));
        let task = &cache[ORIGIN].state.tasks["healthy"];
        assert_eq!(task.state, "acquired");
        assert_eq!(task.timeout_at, Some(now + TTL_MS));
    }

    let fulfilled = execute(
        &io,
        &mut cache,
        &task_fulfill_req("healthy", version, "done"),
        10_100,
        Some(60_000),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fulfilled), 200, "{fulfilled}");
    assert_eq!(fulfilled["data"]["promise"]["state"], "resolved");
    assert_eq!(cache[ORIGIN].state.tasks["healthy"].state, "fulfilled");
}

#[tokio::test]
async fn stuck_handler_loses_ownership_and_old_owner_is_fenced() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let version = create_acquired(
        &io,
        &mut cache,
        "stuck",
        "worker-1",
        60_000,
        1_000,
        Some(LIMIT_MS),
    )
    .await;
    assert_eq!(
        cache[ORIGIN].state.tasks["stuck"].timeout_at,
        Some(1_000 + LIMIT_MS)
    );

    let heartbeat = execute(
        &io,
        &mut cache,
        &task_heartbeat_req("stuck", version, "worker-1"),
        2_000,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(
        heartbeat,
        json!({
            "kind": "task.heartbeat",
            "head": {"corrId": "heartbeat-task", "status": 200, "version": VERSION},
            "data": {},
        })
    );
    assert_eq!(
        cache[ORIGIN].state.tasks["stuck"].timeout_at,
        Some(1_000 + LIMIT_MS),
        "a heartbeat before the deadline is capped at the execution limit"
    );

    let at_limit = execute(
        &io,
        &mut cache,
        &task_heartbeat_req("stuck", version, "worker-1"),
        1_000 + LIMIT_MS,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(at_limit["head"]["status"], 200, "{at_limit}");
    assert_eq!(at_limit["data"], json!({}));
    let task = &cache[ORIGIN].state.tasks["stuck"];
    assert_eq!(task.state, "pending");
    assert_eq!(task.version, version);
    assert_eq!(task.pid, None);
    assert_eq!(task.ttl, None);

    let late_heartbeat = execute(
        &io,
        &mut cache,
        &task_heartbeat_req("stuck", version, "worker-1"),
        6_100,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(
        late_heartbeat,
        json!({
            "kind": "task.heartbeat",
            "head": {"corrId": "heartbeat-task", "status": 200, "version": VERSION},
            "data": {},
        })
    );

    let stale_fulfill = execute(
        &io,
        &mut cache,
        &task_fulfill_req("stuck", version, "old"),
        6_200,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(
        stale_fulfill,
        json!({
            "kind": "task.fulfill",
            "head": {"corrId": "fulfill-task", "status": 409, "version": VERSION},
            "data": "conflict",
        })
    );

    let acquired = execute(
        &io,
        &mut cache,
        &task_acquire_req("stuck", version, "worker-2", 10_000),
        6_300,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&acquired), 200, "{acquired}");
    let next_version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    assert!(next_version > version);

    let old_heartbeat = execute(
        &io,
        &mut cache,
        &task_heartbeat_req("stuck", version, "worker-1"),
        6_400,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(old_heartbeat["head"]["status"], 200, "{old_heartbeat}");
    assert_eq!(old_heartbeat["data"], json!({}));
    assert_eq!(
        cache[ORIGIN].state.tasks["stuck"].pid.as_deref(),
        Some("worker-2")
    );

    let current = execute(
        &io,
        &mut cache,
        &task_fulfill_req("stuck", next_version, "new"),
        6_500,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&current), 200, "{current}");
    assert_eq!(current["data"]["promise"]["value"]["data"], "new");
}

#[tokio::test]
async fn local_admission_wait_counts_toward_the_limit() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let version = create_acquired(
        &io,
        &mut cache,
        "queued",
        "worker-1",
        60_000,
        1_000,
        Some(LIMIT_MS),
    )
    .await;
    assert_eq!(
        cache[ORIGIN].state.tasks["queued"].timeout_at,
        Some(1_000 + LIMIT_MS),
        "the initial lease is capped by the execution limit"
    );

    let heartbeat = execute(
        &io,
        &mut cache,
        &task_heartbeat_req("queued", version, "worker-1"),
        4_000,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&heartbeat), 200, "{heartbeat}");
    assert_eq!(
        cache[ORIGIN].state.tasks["queued"].timeout_at,
        Some(1_000 + LIMIT_MS),
        "time spent queued before the handler starts is part of the limit"
    );

    let at_limit = execute(
        &io,
        &mut cache,
        &task_heartbeat_req("queued", version, "worker-1"),
        1_000 + LIMIT_MS,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&at_limit), 200, "{at_limit}");
    assert_eq!(cache[ORIGIN].state.tasks["queued"].state, "pending");

    let acquired = execute(
        &io,
        &mut cache,
        &task_acquire_req("queued", version, "worker-2", 1_000),
        6_100,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&acquired), 200, "{acquired}");
    assert!(acquired["data"]["task"]["version"].as_i64().unwrap() as i32 > version);
}

#[tokio::test]
async fn no_limit_preserves_unbounded_heartbeat_behavior_and_recorded_state() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let version = create_acquired(
        &io,
        &mut cache,
        "unbounded",
        "worker-1",
        TTL_MS,
        1_000,
        None,
    )
    .await;

    for step in 1..=100 {
        let now = 1_000 + step * TTL_MS;
        let heartbeat = execute(
            &io,
            &mut cache,
            &task_heartbeat_req("unbounded", version, "worker-1"),
            now,
            None,
        )
        .await
        .unwrap();
        assert_eq!(status_of(&heartbeat), 200, "{heartbeat}");
        let task = &cache[ORIGIN].state.tasks["unbounded"];
        assert_eq!(task.state, "acquired");
        assert_eq!(task.timeout_at, Some(now + TTL_MS));
    }

    let state_json = serde_json::to_value(&cache[ORIGIN].state).unwrap();
    assert!(state_json.get("taskAcquiredAt").is_none());

    let fulfilled = execute(
        &io,
        &mut cache,
        &task_fulfill_req("unbounded", version, "done"),
        102_000,
        None,
    )
    .await
    .unwrap();
    assert_eq!(status_of(&fulfilled), 200, "{fulfilled}");
}

#[tokio::test]
async fn limit_expiry_surfaces_interrupted_effect_like_lease_expiry() {
    async fn inspect_after_limit() -> Value {
        let io = MemIo::default();
        let mut cache = Cache::new();
        let version = create_acquired(
            &io,
            &mut cache,
            "limited",
            "worker-1",
            TTL_MS,
            1_000,
            Some(LIMIT_MS),
        )
        .await;
        assert_eq!(
            status_of(
                &execute(
                    &io,
                    &mut cache,
                    &marker_create_req("limited"),
                    1_100,
                    Some(LIMIT_MS)
                )
                .await
                .unwrap()
            ),
            200
        );
        let heartbeat = execute(
            &io,
            &mut cache,
            &task_heartbeat_req("limited", version, "worker-1"),
            1_000 + LIMIT_MS,
            Some(LIMIT_MS),
        )
        .await
        .unwrap();
        assert_eq!(status_of(&heartbeat), 200);
        assert_eq!(cache[ORIGIN].state.tasks["limited"].state, "pending");
        execute(
            &io,
            &mut cache,
            &run_inspect_req("limited"),
            6_100,
            Some(LIMIT_MS),
        )
        .await
        .unwrap()
    }

    async fn inspect_after_lease_expiry() -> Value {
        let io = MemIo::default();
        let mut cache = Cache::new();
        let version =
            create_acquired(&io, &mut cache, "expired", "worker-1", TTL_MS, 1_000, None).await;
        assert_eq!(
            status_of(
                &execute(&io, &mut cache, &marker_create_req("expired"), 1_100, None)
                    .await
                    .unwrap()
            ),
            200
        );
        let timeout_at = cache[ORIGIN].state.tasks["expired"].timeout_at.unwrap();
        assert!(execute(
            &io,
            &mut cache,
            &task_timeout_req("expired", version, timeout_at),
            timeout_at,
            None,
        )
        .await
        .is_none());
        assert_eq!(cache[ORIGIN].state.tasks["expired"].state, "pending");
        execute(
            &io,
            &mut cache,
            &run_inspect_req("expired"),
            timeout_at + 100,
            None,
        )
        .await
        .unwrap()
    }

    let limited = inspect_after_limit().await;
    let expired = inspect_after_lease_expiry().await;
    assert_eq!(status_of(&limited), 200, "{limited}");
    assert_eq!(status_of(&expired), 200, "{expired}");
    for inspection in [&limited, &expired] {
        assert_eq!(inspection["data"]["reason"]["kind"], "interrupted");
        assert_eq!(inspection["data"]["reason"]["action"], "reconcile_effect");
        assert_eq!(inspection["data"]["reason"]["authority"], "unknown");
        assert_eq!(inspection["data"]["root"]["state"], "pending");
        assert_eq!(inspection["data"]["reason"]["state"], "pending");
    }
    assert_eq!(limited["data"]["reason"]["markerId"], "limited/inflight/0");
    assert_eq!(expired["data"]["reason"]["markerId"], "expired/inflight/0");
    assert_eq!(
        limited["data"]["reason"]["kind"],
        expired["data"]["reason"]["kind"]
    );
    assert_eq!(
        limited["data"]["reason"]["action"],
        expired["data"]["reason"]["action"]
    );
}

#[tokio::test]
async fn limit_still_applies_after_state_is_reloaded() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let version = create_acquired(
        &io,
        &mut cache,
        "restarted",
        "worker-1",
        60_000,
        1_000,
        Some(LIMIT_MS),
    )
    .await;
    let (stored, revision) = io.store.lock().unwrap().get(ORIGIN).unwrap().clone();
    let serialized = serde_json::to_vec(&stored).unwrap();
    assert!(String::from_utf8_lossy(&serialized).contains("taskAcquiredAt"));

    // A restart drops the in-memory cache and reads the retained state back.
    let restarted_state: OriginState = serde_json::from_slice(&serialized).unwrap();
    let restarted_io = MemIo::default();
    restarted_io
        .store
        .lock()
        .unwrap()
        .insert(ORIGIN.to_owned(), (restarted_state, revision));
    let mut restarted_cache = Cache::new();

    let heartbeat = execute(
        &restarted_io,
        &mut restarted_cache,
        &task_heartbeat_req("restarted", version, "worker-1"),
        1_000 + LIMIT_MS,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&heartbeat), 200, "{heartbeat}");
    let task = &restarted_cache[ORIGIN].state.tasks["restarted"];
    assert_eq!(task.state, "pending");
    assert_eq!(task.pid, None);

    let acquired = execute(
        &restarted_io,
        &mut restarted_cache,
        &task_acquire_req("restarted", version, "worker-2", 1_000),
        6_100,
        Some(LIMIT_MS),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&acquired), 200, "{acquired}");
    assert!(acquired["data"]["task"]["version"].as_i64().unwrap() as i32 > version);
}

async fn live_send(nc: &async_nats::Client, request: &RawRequest) -> anyhow::Result<Value> {
    use async_nats::HeaderMap;
    use futures::StreamExt;

    let subject = durable_nats::stream::publish_subject(&request.head.origin);
    let inbox = nc.new_inbox();
    let mut subscription = nc.subscribe(inbox.clone()).await?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    nc.publish_with_headers(subject, headers, serde_json::to_vec(request)?.into())
        .await?;
    nc.flush().await?;
    let message = tokio::time::timeout(Duration::from_secs(10), subscription.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("NATS reply subscription closed"))?;
    Ok(serde_json::from_slice(&message.payload)?)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn live_limit_survives_engine_restart() -> anyhow::Result<()> {
    use testcontainers::core::{IntoContainerPort, WaitFor};
    use testcontainers::{GenericImage, ImageExt};
    use tokio::sync::watch;
    use trogon_nats::test_support::{published_port, start_tied};

    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nats_url = format!("nats://127.0.0.1:{port}");
    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;

    let origin = format!("lease-limit-live-{}", std::process::id());
    let task_id = "restart-task";
    let limit = 3_000;
    let create = request_for(
        &origin,
        "task.create",
        "live-create",
        json!({
            "pid": "worker-1",
            "ttl": 60_000,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "live-create-action", "version": VERSION},
                "data": {
                    "id": task_id,
                    "timeoutAt": chrono::Utc::now().timestamp_millis() + 600_000,
                    "param": {},
                    "tags": {"workflow:target": TARGET},
                },
            },
        }),
    );
    let acquire = request_for(
        &origin,
        "task.acquire",
        "live-acquire",
        json!({"id": task_id, "version": 1, "pid": "worker-2", "ttl": 60_000}),
    );
    let heartbeat = request_for(
        &origin,
        "task.heartbeat",
        "live-heartbeat",
        json!({"pid": "worker-1", "tasks": [{"id": task_id, "version": 1}]}),
    );
    let fulfill_old = request_for(
        &origin,
        "task.fulfill",
        "live-fulfill-old",
        json!({
            "id": task_id,
            "version": 1,
            "action": {
                "kind": "promise.settle",
                "head": {"corrId": "live-settle-old", "version": VERSION},
                "data": {"id": task_id, "state": "resolved", "value": {"data": "old"}},
            },
        }),
    );
    let get = request_for(&origin, "task.get", "live-get", json!({"id": task_id}));

    let start_server = |nc: async_nats::Client,
                        js: async_nats::jetstream::Context,
                        nats_url: String|
     -> (watch::Sender<bool>, tokio::task::JoinHandle<()>) {
        let (shutdown, rx) = watch::channel(true);
        let handle = tokio::spawn(async move {
            let _ = durable_nats::server::serve_with_debug_flag_max_deliver_and_limit(
                rx,
                nc,
                js,
                nats_url,
                TASK_RETRY_TTL,
                1,
                vec![],
                false,
                durable_nats::debug::DebugMode::default(),
                None,
                None,
                Some(limit),
            )
            .await;
        });
        (shutdown, handle)
    };

    let (shutdown, server) = start_server(nc.clone(), js.clone(), nats_url.clone());
    tokio::time::sleep(Duration::from_millis(300)).await;

    let created = live_send(&nc, &create).await?;
    assert_eq!(status_of(&created), 200, "{created}");
    assert_eq!(created["data"]["task"]["version"], 1);

    let _ = shutdown.send(false);
    tokio::time::timeout(Duration::from_secs(10), server).await??;

    tokio::time::sleep(Duration::from_millis(3_500)).await;

    let (shutdown, server) = start_server(nc.clone(), js.clone(), nats_url.clone());
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut pending = false;
    let mut last = Value::Null;
    for _ in 0..100 {
        last = live_send(&nc, &get).await?;
        if last["data"]["task"]["state"] == "pending" {
            pending = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(pending, "limit did not survive restart: {last}");

    let old_heartbeat = live_send(&nc, &heartbeat).await?;
    assert_eq!(old_heartbeat["head"]["status"], 200, "{old_heartbeat}");
    assert_eq!(old_heartbeat["data"], json!({}));

    let acquired = live_send(&nc, &acquire).await?;
    assert_eq!(status_of(&acquired), 200, "{acquired}");
    assert_eq!(acquired["data"]["task"]["version"], 2);

    let stale = live_send(&nc, &fulfill_old).await?;
    assert_eq!(stale["head"]["status"], 409, "{stale}");
    assert_eq!(stale["data"], "conflict");

    let _ = shutdown.send(false);
    tokio::time::timeout(Duration::from_secs(10), server).await??;
    Ok(())
}
