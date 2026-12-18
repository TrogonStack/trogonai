//! Operational event coverage through the shared request pipeline.
//!
//! The tests install an in-process dispatcher, drive the same pipeline entry
//! points as the other engine tests, and check event contents, isolation, and
//! the absence of identifiers in rendered fields.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use durable_nats::clock::ServerClock;
use durable_nats::events::{
    self, EventDispatcher, EventObserver, OperationalEvent, OwnershipLossReason, RecoveryPassKind,
    SettlementOutcome, TimerKind, Transport,
};
use durable_nats::pipeline::{
    execute_request_with_io_and_limit, flush_outbox, ExecuteOptions, OutboxStatus, PipelineIo,
};
use durable_nats::protocol::{
    OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, TimeoutSource,
    TASK_TIMEOUT_TYPE_LEASE, VERSION,
};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::store::{Cache, CacheEntry, OriginState, StoreError};
use serde_json::{json, Value};

const ORIGIN: &str = "operational-events-origin";
const TARGET: &str = "nats://workers/main";
const TTL_MS: i64 = 1_000;

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Default)]
struct MemIo {
    store: Mutex<HashMap<String, (OriginState, u64)>>,
    messages: Mutex<Vec<OutgoingMessage>>,
    timeouts: Mutex<Vec<OutgoingTimeout>>,
    /// Number of upcoming saves to refuse as lost compare-and-swap races.
    refuse_saves: Mutex<u32>,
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
        {
            let mut refuse = self.refuse_saves.lock().unwrap();
            if *refuse > 0 {
                *refuse -= 1;
                return Err(StoreError::CasConflict);
            }
        }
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

#[derive(Clone, Default)]
struct CaptureObserver {
    events: Arc<Mutex<Vec<OperationalEvent>>>,
}

impl CaptureObserver {
    fn events(&self) -> Vec<OperationalEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl EventObserver for CaptureObserver {
    fn on_event(&self, event: &OperationalEvent) {
        self.events.lock().unwrap().push(*event);
    }
}

struct PanicObserver;

impl EventObserver for PanicObserver {
    fn on_event(&self, _event: &OperationalEvent) {
        panic!("observer panic");
    }
}

#[derive(Clone)]
struct Gate {
    open: Arc<(Mutex<bool>, Condvar)>,
}

impl Gate {
    fn closed() -> Self {
        Self {
            open: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    fn wait(&self) {
        let (lock, condvar) = &*self.open;
        let mut open = lock.lock().unwrap();
        while !*open {
            open = condvar.wait(open).unwrap();
        }
    }

    fn open(&self) {
        let (lock, condvar) = &*self.open;
        *lock.lock().unwrap() = true;
        condvar.notify_all();
    }
}

struct BlockingObserver {
    gate: Gate,
}

impl EventObserver for BlockingObserver {
    fn on_event(&self, _event: &OperationalEvent) {
        self.gate.wait();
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
                    "param": {"payload": "payload-sentinel"},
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

fn promise_create_req(id: &str) -> RawRequest {
    request_for(
        ORIGIN,
        "promise.create",
        "create-promise",
        json!({
            "id": id,
            "timeoutAt": 600_000,
            "param": {},
            "tags": {"workflow:target": TARGET},
        }),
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

fn task_fulfill_req(id: &str, version: i32) -> RawRequest {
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
                    "value": {"data": "done"},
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

async fn execute_bytes(
    io: &MemIo,
    cache: &mut Cache,
    req: &RawRequest,
    now: i64,
    limit: Option<i64>,
) -> Option<Vec<u8>> {
    let clock = ServerClock::process();
    let recovery = OutboxRecovery::new();
    execute_request_with_io_and_limit(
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
            retry_ttl: durable_nats::protocol::TASK_RETRY_TTL,
            clock: &clock,
            recovery: &recovery,
        },
        limit,
    )
    .await
    .unwrap()
}

async fn execute_value(
    io: &MemIo,
    cache: &mut Cache,
    req: &RawRequest,
    now: i64,
    limit: Option<i64>,
) -> Option<Value> {
    execute_bytes(io, cache, req, now, limit)
        .await
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
}

async fn wait_for_events(capture: &CaptureObserver, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while capture.events().len() < count {
        assert!(Instant::now() < deadline, "timed out waiting for events");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn install(capture: &CaptureObserver) -> EventDispatcher {
    let dispatcher = EventDispatcher::new(vec![Arc::new(capture.clone())]);
    events::set_dispatcher(dispatcher.clone());
    dispatcher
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
    let response = execute_value(io, cache, &task_create_req(id, pid, ttl), now, limit)
        .await
        .unwrap();
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"]["task"]["version"].as_i64().unwrap() as i32
}

#[tokio::test]
async fn healthy_run_emits_typed_sequence_with_bounded_dimensions() {
    let _guard = TEST_LOCK.lock().await;
    let capture = CaptureObserver::default();
    let _dispatcher = install(&capture);
    let io = MemIo::default();
    let mut cache = Cache::new();

    let version = create_acquired(
        &io,
        &mut cache,
        "healthy-task",
        "worker-1",
        TTL_MS,
        1_000,
        None,
    )
    .await;
    let fulfilled = execute_value(
        &io,
        &mut cache,
        &task_fulfill_req("healthy-task", version),
        2_000,
        None,
    )
    .await
    .unwrap();
    assert_eq!(fulfilled["head"]["status"], 200, "{fulfilled}");

    wait_for_events(&capture, 5).await;
    let events = capture.events();
    assert_eq!(
        events,
        vec![
            OperationalEvent::TaskAcquired {
                transport: Transport::InProcess,
            },
            OperationalEvent::QueueProgress { pending_tasks: 0 },
            OperationalEvent::PromiseSettled {
                outcome: SettlementOutcome::Resolved,
            },
            OperationalEvent::TaskSettled {
                outcome: SettlementOutcome::Resolved,
            },
            OperationalEvent::QueueProgress { pending_tasks: 0 },
        ]
    );
}

// A lost compare-and-swap race reruns the handler. Only the attempt whose
// state was saved may report events, or one admission is counted several times.
#[tokio::test]
async fn retried_save_reports_each_event_once() {
    let _guard = TEST_LOCK.lock().await;
    let capture = CaptureObserver::default();
    let _dispatcher = install(&capture);
    let io = MemIo::default();
    let mut cache = Cache::new();
    *io.refuse_saves.lock().unwrap() = 2;

    create_acquired(
        &io,
        &mut cache,
        "contended-task",
        "worker-1",
        TTL_MS,
        1_000,
        None,
    )
    .await;
    assert_eq!(*io.refuse_saves.lock().unwrap(), 0);

    wait_for_events(&capture, 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        capture.events(),
        vec![
            OperationalEvent::TaskAcquired {
                transport: Transport::InProcess,
            },
            OperationalEvent::QueueProgress { pending_tasks: 0 },
        ]
    );
}

#[tokio::test]
async fn acquire_from_pending_emits_admission_and_queue_depth() {
    let _guard = TEST_LOCK.lock().await;
    let capture = CaptureObserver::default();
    let _dispatcher = install(&capture);
    let io = MemIo::default();
    let mut cache = Cache::new();

    let created = execute_value(
        &io,
        &mut cache,
        &promise_create_req("pending-task"),
        1_000,
        None,
    )
    .await
    .unwrap();
    assert_eq!(created["head"]["status"], 200, "{created}");
    assert_eq!(cache[ORIGIN].state.tasks["pending-task"].state, "pending");

    let acquired = execute_value(
        &io,
        &mut cache,
        &task_acquire_req("pending-task", 0, "worker-2", TTL_MS),
        1_100,
        None,
    )
    .await
    .unwrap();
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");

    wait_for_events(&capture, 3).await;
    assert_eq!(
        capture.events(),
        vec![
            OperationalEvent::QueueProgress { pending_tasks: 1 },
            OperationalEvent::TaskAcquired {
                transport: Transport::InProcess,
            },
            OperationalEvent::QueueProgress { pending_tasks: 0 },
        ]
    );
}

#[tokio::test]
async fn stalled_run_reports_ownership_loss_without_old_owner_settlement() {
    let _guard = TEST_LOCK.lock().await;
    let capture = CaptureObserver::default();
    let _dispatcher = install(&capture);
    let io = MemIo::default();
    let mut cache = Cache::new();

    let lease_version = create_acquired(
        &io,
        &mut cache,
        "lease-stalled",
        "worker-lease",
        TTL_MS,
        1_000,
        None,
    )
    .await;
    let lease_timeout_at = cache[ORIGIN].state.tasks["lease-stalled"]
        .timeout_at
        .unwrap();
    execute_bytes(
        &io,
        &mut cache,
        &task_timeout_req("lease-stalled", lease_version, lease_timeout_at),
        3_500,
        None,
    )
    .await;

    let limit_version = create_acquired(
        &io,
        &mut cache,
        "limit-stalled",
        "worker-limit",
        60_000,
        1_000,
        Some(5_000),
    )
    .await;
    execute_value(
        &io,
        &mut cache,
        &task_heartbeat_req("limit-stalled", limit_version, "worker-limit"),
        6_000,
        Some(5_000),
    )
    .await;

    let stale_fulfill = execute_value(
        &io,
        &mut cache,
        &task_fulfill_req("limit-stalled", limit_version),
        7_000,
        Some(5_000),
    )
    .await
    .unwrap();
    assert_eq!(stale_fulfill["head"]["status"], 409, "{stale_fulfill}");

    wait_for_events(&capture, 10).await;
    let events = capture.events();
    assert!(events.contains(&OperationalEvent::TimerFiredLate {
        timer: TimerKind::TaskLease,
        lateness_ms: 1_500,
    }));
    assert!(events.contains(&OperationalEvent::TaskOwnershipLost {
        reason: OwnershipLossReason::LeaseExpired,
    }));
    assert!(events.contains(&OperationalEvent::TaskOwnershipLost {
        reason: OwnershipLossReason::ExecutionLimitReached,
    }));
    assert!(!events.iter().any(|event| matches!(
        event,
        OperationalEvent::TaskSettled { .. } | OperationalEvent::PromiseSettled { .. }
    )));
    assert_eq!(cache[ORIGIN].state.tasks["lease-stalled"].state, "pending");
    assert_eq!(cache[ORIGIN].state.tasks["limit-stalled"].state, "pending");
}

#[tokio::test]
async fn recovery_pass_reports_examined_and_repaired_items() {
    let _guard = TEST_LOCK.lock().await;
    let capture = CaptureObserver::default();
    let _dispatcher = install(&capture);
    let io = MemIo::default();
    let raw = serde_json::value::RawValue::from_string("{}".to_owned()).unwrap();
    let state = OriginState::new(ORIGIN);
    let state = OriginState {
        messages: vec![OutgoingMessage {
            lease: None,
            key: "execute:recovery-task".to_owned(),
            address: "nats://workers/main".to_owned(),
            headers: None,
            message: raw.clone(),
            confirm: false,
        }],
        timeouts: vec![OutgoingTimeout {
            source: TimeoutSource::Request,
            lease: None,
            op: "publish".to_owned(),
            subject: "workflow.timers.recovery-task".to_owned(),
            schedule_at: "@at 2026-01-01T00:00:00Z".to_owned(),
            target: "workflow.origin".to_owned(),
            headers: None,
            message: Some(raw),
        }],
        ..state
    };
    io.store
        .lock()
        .unwrap()
        .insert(ORIGIN.to_owned(), (state, 1));

    let mut cache = Cache::new();
    let status = flush_outbox(&io, &mut cache, ORIGIN, &ServerClock::process()).await;
    assert_eq!(status, OutboxStatus::Empty);

    wait_for_events(&capture, 2).await;
    let events = capture.events();
    assert!(events.contains(&OperationalEvent::RecoveryPassStarted {
        kind: RecoveryPassKind::Outbox,
    }));
    let finished = events
        .iter()
        .find_map(|event| match event {
            OperationalEvent::RecoveryPassFinished {
                kind: RecoveryPassKind::Outbox,
                items_examined,
                items_repaired,
                duration_ms,
            } => Some((*items_examined, *items_repaired, *duration_ms)),
            _ => None,
        })
        .expect("recovery pass finished event");
    assert_eq!(finished.0, 2);
    assert_eq!(finished.1, 2);
}

async fn isolation_scenario(dispatcher: EventDispatcher) -> (Vec<Vec<u8>>, Vec<u8>) {
    events::set_dispatcher(dispatcher);
    let io = MemIo::default();
    let mut cache = Cache::new();
    let mut replies = Vec::new();
    for index in 0..4 {
        let id = format!("isolation-task-{index}");
        let created = execute_bytes(
            &io,
            &mut cache,
            &task_create_req(&id, "worker-isolation", TTL_MS),
            1_000,
            None,
        )
        .await
        .unwrap();
        let version = serde_json::from_slice::<Value>(&created).unwrap()["data"]["task"]["version"]
            .as_i64()
            .unwrap() as i32;
        replies.push(created);
        replies.push(
            execute_bytes(
                &io,
                &mut cache,
                &task_fulfill_req(&id, version),
                2_000,
                None,
            )
            .await
            .unwrap(),
        );
    }
    let state = io
        .store
        .lock()
        .unwrap()
        .get(ORIGIN)
        .map(|(state, _)| {
            // Sorting map keys makes identical logical state produce identical
            // bytes regardless of hash iteration order. Sorted explicitly: test
            // builds get serde_json's preserve_order through trogon-nats.
            let mut value = serde_json::to_value(state).unwrap();
            value.sort_all_objects();
            serde_json::to_vec(&value).unwrap()
        })
        .unwrap();
    (replies, state)
}

#[tokio::test]
async fn faulty_observers_do_not_change_replies_or_stored_state() {
    let _guard = TEST_LOCK.lock().await;

    let baseline = isolation_scenario(EventDispatcher::new(Vec::new())).await;

    let panic_dispatcher = EventDispatcher::with_capacity(vec![Arc::new(PanicObserver)], 64);
    let panicked = isolation_scenario(panic_dispatcher.clone()).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while panic_dispatcher.panicked() == 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for panic count"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(panic_dispatcher.panicked() > 0);
    assert_eq!(panicked, baseline);

    let gate = Gate::closed();
    let blocking_dispatcher =
        EventDispatcher::with_capacity(vec![Arc::new(BlockingObserver { gate: gate.clone() })], 4);
    let run = tokio::time::timeout(
        Duration::from_secs(10),
        isolation_scenario(blocking_dispatcher.clone()),
    )
    .await;
    let blocked_drops = blocking_dispatcher.dropped();
    gate.open();
    let blocked = run.expect("request path blocked on an observer");
    let deadline = Instant::now() + Duration::from_secs(5);
    while blocking_dispatcher.dropped() == 0 && blocked_drops == 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for drop count"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(blocking_dispatcher.dropped() > 0);
    assert_eq!(blocked, baseline);
}

#[tokio::test]
async fn rendered_events_contain_no_identifiers_or_payloads() {
    let _guard = TEST_LOCK.lock().await;
    let capture = CaptureObserver::default();
    let _dispatcher = install(&capture);
    let io = MemIo::default();
    let mut cache = Cache::new();

    let sentinel_origin = "origin-sentinel-7f3a";
    let sentinel_task = "task-sentinel-9b21";
    let sentinel_pid = "pid-sentinel-41c0";
    let request = RawRequest {
        kind: "task.create".to_owned(),
        head: RequestHead {
            corr_id: "corr-sentinel-0a11".to_owned(),
            version: VERSION.to_owned(),
            origin: sentinel_origin.to_owned(),
            debug_time: None,
        },
        data: serde_json::value::RawValue::from_string(
            json!({
                "pid": sentinel_pid,
                "ttl": TTL_MS,
                "action": {
                    "kind": "promise.create",
                    "head": {"corrId": "action-sentinel-77", "version": VERSION},
                    "data": {
                        "id": sentinel_task,
                        "timeoutAt": 600_000,
                        "param": {"payload": "payload-sentinel-52ee"},
                        "tags": {
                            "workflow:target": "nats://workers/worker-sentinel-8d31",
                            "workflow:function": "function-sentinel-6b02",
                        },
                    },
                },
            })
            .to_string(),
        )
        .unwrap(),
    };
    let clock = ServerClock::process();
    let recovery = OutboxRecovery::new();
    let response = execute_request_with_io_and_limit(
        &io,
        None,
        &mut cache,
        sentinel_origin,
        &request,
        ExecuteOptions {
            now: 1_000,
            headers: None,
            debug: false,
            publish_outbox: true,
            server_url: "",
            retry_ttl: durable_nats::protocol::TASK_RETRY_TTL,
            clock: &clock,
            recovery: &recovery,
        },
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&response).unwrap()["head"]["status"],
        200
    );

    wait_for_events(&capture, 2).await;
    let needles = [
        "sentinel",
        sentinel_origin,
        sentinel_task,
        sentinel_pid,
        "worker-sentinel",
        "function-sentinel",
        "payload-sentinel",
        "corr-sentinel",
    ];
    for event in capture.events() {
        let rendered = event.render().to_ascii_lowercase();
        let debug = format!("{event:?}").to_ascii_lowercase();
        for needle in needles {
            let needle = needle.to_ascii_lowercase();
            assert!(!rendered.contains(&needle), "{rendered} contains {needle}");
            assert!(!debug.contains(&needle), "{debug} contains {needle}");
        }
    }
}
