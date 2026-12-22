//! Faults at the handoff between independently tested lifecycle features.
//!
//! The deterministic cases use the shared execution pipeline with an in-memory
//! CAS store. A separate effect ledger records broker-bound effects and fake
//! provider applications so durable state is never the only evidence.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::Duration;

use durable_nats::clock::ServerClock;
use durable_nats::handler::dispatch;
use durable_nats::pipeline::{
    execute_request_with_io, flush_outbox, ExecuteOptions, OutboxStatus, PipelineIo,
};
use durable_nats::protocol::{
    OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, TASK_RETRY_TTL,
    TASK_TIMEOUT_TYPE_LEASE, VERSION,
};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::store::{Cache, CacheEntry, OriginState, StoreError};
use serde_json::{json, Value};

const ORIGIN: &str = "fault-intersection";
const TIMER: &str = "durable-timer";
const WAITER: &str = "timer-waiter";
const TERMINAL: &str = "already-terminal";
const TASK: &str = "leased-task";
const PARENT: &str = "settle-parent";
const CHILD: &str = "settle-child";
const WORKER_1: &str = "worker-1";
const WORKER_2: &str = "worker-2";
const TARGET: &str = "nats://workers/main";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FaultPoint {
    RestoredAfterDeadline,
    TimerRegistrationRepublished,
    OverdueTimerDelivered,
    DuplicateTimerDelivered,
    LeaseExpiryObserved,
    ReplacementWorkerCompleted,
    SlowProviderCallPending,
    LateProviderResponse,
    LateSettleFenced,
    SettlementReplyDropped,
    RedeliveryProcessed,
    CallerRetryProcessed,
    BrokerRedeliveryObserved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProviderApplication {
    worker: String,
    effect: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SettlementAttempt {
    worker: String,
    status: i64,
}

#[derive(Default)]
struct EffectLedger {
    messages: Vec<OutgoingMessage>,
    timeouts: Vec<OutgoingTimeout>,
    faults: BTreeSet<FaultPoint>,
    provider_applications: Vec<ProviderApplication>,
    settlement_attempts: Vec<SettlementAttempt>,
}

#[derive(Default)]
struct MemIo {
    store: Mutex<HashMap<String, (OriginState, u64)>>,
    ledger: Mutex<EffectLedger>,
}

impl MemIo {
    fn seed(&self, state: OriginState, revision: u64) {
        self.store
            .lock()
            .unwrap()
            .insert(state.origin.clone(), (state, revision));
    }

    fn stored(&self) -> (OriginState, u64) {
        let store = self.store.lock().unwrap();
        let (state, revision) = store.get(ORIGIN).expect("stored origin state");
        (state.clone(), *revision)
    }

    fn record_fault(&self, fault: FaultPoint) {
        self.ledger.lock().unwrap().faults.insert(fault);
    }

    fn apply_provider_effect(&self, worker: &str, effect: &str) {
        self.ledger
            .lock()
            .unwrap()
            .provider_applications
            .push(ProviderApplication {
                worker: worker.to_owned(),
                effect: effect.to_owned(),
            });
    }

    fn record_settlement_attempt(&self, worker: &str, status: i64) {
        self.ledger
            .lock()
            .unwrap()
            .settlement_attempts
            .push(SettlementAttempt {
                worker: worker.to_owned(),
                status,
            });
    }

    fn published_message_count(&self, key: &str) -> usize {
        self.ledger
            .lock()
            .unwrap()
            .messages
            .iter()
            .filter(|message| message.key == key)
            .count()
    }

    fn published_timeout_count(&self, op: &str, subject: &str) -> usize {
        self.ledger
            .lock()
            .unwrap()
            .timeouts
            .iter()
            .filter(|timeout| timeout.op == op && timeout.subject == subject)
            .count()
    }

    fn published_timeout(&self, op: &str, subject: &str) -> OutgoingTimeout {
        self.ledger
            .lock()
            .unwrap()
            .timeouts
            .iter()
            .find(|timeout| timeout.op == op && timeout.subject == subject)
            .cloned()
            .expect("published timeout")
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
        self.ledger
            .lock()
            .unwrap()
            .messages
            .extend(messages.iter().cloned());
        Ok(())
    }

    async fn publish_timeouts(&self, timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        self.ledger
            .lock()
            .unwrap()
            .timeouts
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

fn promise_create_req(origin: &str, id: &str, timeout_at: i64, tags: Value) -> RawRequest {
    request_for(
        origin,
        "promise.create",
        "create-promise",
        json!({
            "id": id,
            "timeoutAt": timeout_at,
            "param": {},
            "tags": tags,
        }),
    )
}

fn task_create_req(
    origin: &str,
    id: &str,
    pid: &str,
    ttl: i64,
    timeout_at: i64,
    target: &str,
) -> RawRequest {
    request_for(
        origin,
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
                    "timeoutAt": timeout_at,
                    "param": {},
                    "tags": {"workflow:target": target},
                },
            },
        }),
    )
}

fn task_acquire_req(origin: &str, id: &str, version: i32, pid: &str, ttl: i64) -> RawRequest {
    request_for(
        origin,
        "task.acquire",
        "acquire-task",
        json!({"id": id, "version": version, "pid": pid, "ttl": ttl}),
    )
}

fn task_timeout_req(
    origin: &str,
    id: &str,
    version: i32,
    timeout_type: i32,
    timeout_at: i64,
) -> RawRequest {
    request_for(
        origin,
        "task.timeout",
        "timeout-task",
        json!({
            "id": id,
            "version": version,
            "type": timeout_type,
            "timeoutAt": timeout_at,
        }),
    )
}

fn task_suspend_req(origin: &str, awaiter: &str, version: i32, awaited: &str) -> RawRequest {
    request_for(
        origin,
        "task.suspend",
        "suspend-task",
        json!({
            "id": awaiter,
            "version": version,
            "actions": [{
                "kind": "promise.register_callback",
                "head": {"corrId": "callback-action", "version": VERSION},
                "data": {"awaiter": awaiter, "awaited": awaited},
            }],
        }),
    )
}

fn task_fulfill_req(
    origin: &str,
    corr_id: &str,
    id: &str,
    version: i32,
    state: &str,
    value: &str,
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
                "head": {"corrId": "settle-action", "version": VERSION},
                "data": {
                    "id": id,
                    "state": state,
                    "value": {"data": value},
                },
            },
        }),
    )
}

fn promise_get_req(origin: &str, id: &str) -> RawRequest {
    request_for(origin, "promise.get", "get-promise", json!({"id": id}))
}

fn status_of(response: &Value) -> i64 {
    response["head"]["status"].as_i64().unwrap()
}

async fn execute(
    io: &MemIo,
    cache: &mut Cache,
    request: &RawRequest,
    now: i64,
    publish_outbox: bool,
) -> Option<Value> {
    let clock = ServerClock::with_local_source(move || now);
    let recovery = OutboxRecovery::new();
    let response = execute_request_with_io(
        io,
        None,
        cache,
        ORIGIN,
        request,
        ExecuteOptions {
            now,
            headers: None,
            debug: false,
            publish_outbox,
            server_url: "",
            retry_ttl: TASK_RETRY_TTL,
            clock: &clock,
            recovery: &recovery,
        },
    )
    .await
    .unwrap();
    response.map(|bytes| serde_json::from_slice(&bytes).unwrap())
}

fn dispatch_value(state: &mut OriginState, request: &RawRequest, now: i64) -> Value {
    let response = dispatch(state, request, None, None, now, false).unwrap();
    serde_json::from_slice(&response).unwrap()
}

fn json_of<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

#[tokio::test]
async fn restored_overdue_timer_fires_once_and_resumes_waiter_without_touching_terminal_state() {
    const TIMER_DUE: i64 = 10_000;
    let mut state = OriginState::new(ORIGIN);
    let timer = promise_create_req(ORIGIN, TIMER, TIMER_DUE, json!({"workflow:timer": "true"}));
    assert_eq!(status_of(&dispatch_value(&mut state, &timer, 1_000)), 200);

    let waiter = task_create_req(ORIGIN, WAITER, WORKER_1, 5_000, 60_000, TARGET);
    assert_eq!(status_of(&dispatch_value(&mut state, &waiter, 1_010)), 200);
    let suspend = task_suspend_req(ORIGIN, WAITER, 1, TIMER);
    assert_eq!(status_of(&dispatch_value(&mut state, &suspend, 1_020)), 200);

    let terminal = task_create_req(ORIGIN, TERMINAL, WORKER_1, 5_000, 60_000, TARGET);
    assert_eq!(
        status_of(&dispatch_value(&mut state, &terminal, 1_030)),
        200
    );
    let finish_terminal =
        task_fulfill_req(ORIGIN, "terminal-settle", TERMINAL, 1, "resolved", "done");
    assert_eq!(
        status_of(&dispatch_value(&mut state, &finish_terminal, 1_040)),
        200
    );

    // Keep only the timer registration that a stopped process had not
    // published yet. The other setup effects are already settled.
    let timer_subject = durable_nats::stream::promise_timeout_subject(ORIGIN, TIMER);
    state
        .timeouts
        .retain(|timeout| timeout.subject == timer_subject);
    state.messages.clear();
    assert!(state.promises[TIMER].is_pending());
    assert_eq!(state.tasks[WAITER].state, "suspended");
    let terminal_promise_before = json_of(&state.promises[TERMINAL]);
    let terminal_task_before = json_of(&state.tasks[TERMINAL]);
    let restore_now = state.promises[TIMER].timeout_at + 100;

    let io = MemIo::default();
    io.seed(state, 7);
    let mut cache = Cache::new();
    let clock = ServerClock::with_local_source(move || restore_now);
    assert!(restore_now > TIMER_DUE);
    io.record_fault(FaultPoint::RestoredAfterDeadline);

    assert_eq!(
        flush_outbox(&io, &mut cache, ORIGIN, &clock).await,
        OutboxStatus::Empty
    );
    io.record_fault(FaultPoint::TimerRegistrationRepublished);
    assert_eq!(
        io.published_timeout_count("publish", &timer_subject),
        1,
        "restoration must republish the retained overdue registration once"
    );
    let registration = io.published_timeout("publish", &timer_subject);
    let broker_delivery: RawRequest = serde_json::from_str(
        registration
            .message
            .as_ref()
            .expect("timer registration body")
            .get(),
    )
    .unwrap();

    io.record_fault(FaultPoint::OverdueTimerDelivered);
    assert!(
        execute(&io, &mut cache, &broker_delivery, restore_now, true)
            .await
            .is_none()
    );

    let (after_fire, fired_revision) = io.stored();
    assert!(fired_revision > 7);
    assert_eq!(after_fire.promises[TIMER].state, "resolved");
    assert_eq!(after_fire.promises[TIMER].settled_at, Some(TIMER_DUE));
    assert_eq!(after_fire.tasks[WAITER].state, "pending");
    assert_eq!(after_fire.tasks[WAITER].version, 1);
    assert_eq!(after_fire.tasks[WAITER].resumes, vec![TIMER.to_owned()]);
    assert_eq!(
        after_fire.tasks[WAITER].timeout_at,
        Some(restore_now + TASK_RETRY_TTL)
    );
    assert!(after_fire.messages.is_empty());
    assert!(after_fire.timeouts.is_empty());
    assert_eq!(
        json_of(&after_fire.promises[TERMINAL]),
        terminal_promise_before
    );
    assert_eq!(json_of(&after_fire.tasks[TERMINAL]), terminal_task_before);
    assert_eq!(
        io.published_message_count(&format!("execute:{WAITER}")),
        1,
        "the waiting task must be resumed once"
    );

    let committed = json_of(&after_fire);
    io.record_fault(FaultPoint::DuplicateTimerDelivered);
    assert!(
        execute(&io, &mut cache, &broker_delivery, restore_now + 1, true,)
            .await
            .is_none()
    );
    let (after_duplicate, duplicate_revision) = io.stored();
    assert_eq!(duplicate_revision, fired_revision);
    assert_eq!(json_of(&after_duplicate), committed);
    assert_eq!(
        io.published_message_count(&format!("execute:{WAITER}")),
        1,
        "a duplicate broker delivery must not resume the waiter again"
    );
    assert_eq!(
        json_of(&after_duplicate.promises[TERMINAL]),
        terminal_promise_before
    );
    assert_eq!(
        json_of(&after_duplicate.tasks[TERMINAL]),
        terminal_task_before
    );

    let ledger = io.ledger.lock().unwrap();
    for fault in [
        FaultPoint::RestoredAfterDeadline,
        FaultPoint::TimerRegistrationRepublished,
        FaultPoint::OverdueTimerDelivered,
        FaultPoint::DuplicateTimerDelivered,
    ] {
        assert!(ledger.faults.contains(&fault), "missing fault {fault:?}");
    }
}

#[tokio::test]
async fn lease_takeover_fences_late_settlement_but_records_both_provider_effects() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let create = task_create_req(ORIGIN, TASK, WORKER_1, 5_000, 60_000, TARGET);
    let created = execute(&io, &mut cache, &create, 1_000, true)
        .await
        .unwrap();
    assert_eq!(status_of(&created), 200, "{created}");
    assert_eq!(created["data"]["task"]["version"], 1);
    assert_eq!(created["data"]["task"]["pid"], WORKER_1);
    assert_eq!(io.stored().0.tasks[TASK].state, "acquired");
    io.record_fault(FaultPoint::SlowProviderCallPending);
    let lease_deadline = io.stored().0.tasks[TASK].timeout_at.unwrap();

    let lease_timeout = task_timeout_req(ORIGIN, TASK, 1, TASK_TIMEOUT_TYPE_LEASE, lease_deadline);
    assert!(
        execute(&io, &mut cache, &lease_timeout, lease_deadline, true)
            .await
            .is_none()
    );
    io.record_fault(FaultPoint::LeaseExpiryObserved);
    let (expired, _) = io.stored();
    assert_eq!(expired.tasks[TASK].state, "pending");
    assert_eq!(expired.tasks[TASK].version, 1);
    assert_eq!(expired.tasks[TASK].pid, None);

    let acquire = task_acquire_req(ORIGIN, TASK, 1, WORKER_2, 5_000);
    let acquired = execute(&io, &mut cache, &acquire, lease_deadline + 1, true)
        .await
        .unwrap();
    assert_eq!(status_of(&acquired), 200, "{acquired}");
    assert_eq!(acquired["data"]["task"]["version"], 2);

    io.apply_provider_effect(WORKER_2, "charge-order");
    let replacement = task_fulfill_req(ORIGIN, "replacement", TASK, 2, "resolved", "worker-2");
    let replacement = execute(&io, &mut cache, &replacement, lease_deadline + 2, true)
        .await
        .unwrap();
    io.record_settlement_attempt(WORKER_2, status_of(&replacement));
    assert_eq!(status_of(&replacement), 200, "{replacement}");
    io.record_fault(FaultPoint::ReplacementWorkerCompleted);
    let (_, committed_revision) = io.stored();

    // The engine can fence the late commit, but it cannot retract a provider
    // call that the first worker already made.
    io.apply_provider_effect(WORKER_1, "charge-order");
    io.record_fault(FaultPoint::LateProviderResponse);
    let late = task_fulfill_req(ORIGIN, "late", TASK, 1, "resolved", "worker-1");
    let late = execute(&io, &mut cache, &late, lease_deadline + 3, true)
        .await
        .unwrap();
    io.record_settlement_attempt(WORKER_1, status_of(&late));
    assert_eq!(status_of(&late), 409, "{late}");
    io.record_fault(FaultPoint::LateSettleFenced);

    let (state, revision) = io.stored();
    assert_eq!(revision, committed_revision);
    assert_eq!(state.promises[TASK].state, "resolved");
    assert_eq!(state.promises[TASK].value.data.as_deref(), Some("worker-2"));
    assert_eq!(state.tasks[TASK].state, "fulfilled");
    assert_eq!(state.tasks[TASK].version, 2);
    assert_eq!(state.tasks[TASK].pid, None);
    assert_eq!(state.tasks[TASK].timeout_at, None);
    assert!(state.messages.is_empty());
    assert!(state.timeouts.is_empty());

    let ledger = io.ledger.lock().unwrap();
    assert_eq!(
        ledger.provider_applications,
        vec![
            ProviderApplication {
                worker: WORKER_2.to_owned(),
                effect: "charge-order".to_owned(),
            },
            ProviderApplication {
                worker: WORKER_1.to_owned(),
                effect: "charge-order".to_owned(),
            },
        ]
    );
    assert_eq!(
        ledger.settlement_attempts,
        vec![
            SettlementAttempt {
                worker: WORKER_2.to_owned(),
                status: 200,
            },
            SettlementAttempt {
                worker: WORKER_1.to_owned(),
                status: 409,
            },
        ]
    );
    for fault in [
        FaultPoint::LeaseExpiryObserved,
        FaultPoint::ReplacementWorkerCompleted,
        FaultPoint::SlowProviderCallPending,
        FaultPoint::LateProviderResponse,
        FaultPoint::LateSettleFenced,
    ] {
        assert!(ledger.faults.contains(&fault), "missing fault {fault:?}");
    }
}

#[tokio::test]
async fn lost_settle_reply_with_redelivery_and_retry_commits_and_notifies_once() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let parent = task_create_req(ORIGIN, PARENT, "parent-worker", 5_000, 60_000, TARGET);
    assert_eq!(
        status_of(
            &execute(&io, &mut cache, &parent, 1_000, true)
                .await
                .unwrap()
        ),
        200
    );
    let child = task_create_req(ORIGIN, CHILD, WORKER_1, 5_000, 60_000, TARGET);
    assert_eq!(
        status_of(&execute(&io, &mut cache, &child, 1_010, true).await.unwrap()),
        200
    );
    let suspend = task_suspend_req(ORIGIN, PARENT, 1, CHILD);
    assert_eq!(
        status_of(
            &execute(&io, &mut cache, &suspend, 1_020, true)
                .await
                .unwrap()
        ),
        200
    );
    let notification_key = format!("execute:{PARENT}");
    assert_eq!(io.published_message_count(&notification_key), 0);

    let settle = task_fulfill_req(ORIGIN, "same-settlement", CHILD, 1, "resolved", "committed");
    let first = execute(&io, &mut cache, &settle, 2_000, true)
        .await
        .unwrap();
    assert_eq!(status_of(&first), 200, "{first}");
    drop(first);
    io.record_fault(FaultPoint::SettlementReplyDropped);
    let (committed_state, committed_revision) = io.stored();
    assert_eq!(committed_state.promises[CHILD].state, "resolved");
    assert_eq!(committed_state.tasks[CHILD].state, "fulfilled");
    assert_eq!(io.published_message_count(&notification_key), 1);
    let committed_promise = json_of(&committed_state.promises[CHILD]);
    let committed_task = json_of(&committed_state.tasks[CHILD]);
    let committed_parent = json_of(&committed_state.tasks[PARENT]);

    let mut redelivery_cache = Cache::new();
    let redelivered = execute(&io, &mut redelivery_cache, &settle, 2_100, true)
        .await
        .unwrap();
    assert_eq!(status_of(&redelivered), 409, "{redelivered}");
    io.record_fault(FaultPoint::RedeliveryProcessed);

    let mut retry_cache = Cache::new();
    let retried = execute(&io, &mut retry_cache, &settle, 2_200, true)
        .await
        .unwrap();
    assert_eq!(status_of(&retried), 409, "{retried}");
    io.record_fault(FaultPoint::CallerRetryProcessed);

    let mut read_cache = Cache::new();
    let read = execute(
        &io,
        &mut read_cache,
        &promise_get_req(ORIGIN, CHILD),
        2_300,
        true,
    )
    .await
    .unwrap();
    assert_eq!(status_of(&read), 200, "{read}");
    assert_eq!(read["data"]["promise"]["state"], "resolved");
    assert_eq!(read["data"]["promise"]["value"]["data"], "committed");

    let (after, revision) = io.stored();
    assert_eq!(revision, committed_revision);
    assert_eq!(json_of(&after.promises[CHILD]), committed_promise);
    assert_eq!(json_of(&after.tasks[CHILD]), committed_task);
    assert_eq!(json_of(&after.tasks[PARENT]), committed_parent);
    assert_eq!(after.tasks[PARENT].state, "pending");
    assert_eq!(after.tasks[PARENT].resumes, vec![CHILD.to_owned()]);
    assert!(!after.callbacks.contains_key(CHILD));
    assert!(after.messages.is_empty());
    assert!(after.timeouts.is_empty());
    assert_eq!(
        io.published_message_count(&notification_key),
        1,
        "redelivery and retry must not publish a second parent notification"
    );

    let ledger = io.ledger.lock().unwrap();
    for fault in [
        FaultPoint::SettlementReplyDropped,
        FaultPoint::RedeliveryProcessed,
        FaultPoint::CallerRetryProcessed,
    ] {
        assert!(ledger.faults.contains(&fault), "missing fault {fault:?}");
    }
}

async fn live_execute(
    nc: &async_nats::Client,
    js: &async_nats::jetstream::Context,
    kv: &async_nats::jetstream::kv::Store,
    clock: &ServerClock,
    request: &RawRequest,
    now: i64,
) -> anyhow::Result<Option<Value>> {
    use durable_nats::pipeline::NatsIo;

    let io = NatsIo { nc, js, kv };
    let recovery = OutboxRecovery::new();
    let mut cache = Cache::new();
    let response = execute_request_with_io(
        &io,
        Some(js),
        &mut cache,
        ORIGIN,
        request,
        ExecuteOptions {
            now,
            headers: None,
            debug: false,
            publish_outbox: true,
            server_url: "",
            retry_ttl: TASK_RETRY_TTL,
            clock,
            recovery: &recovery,
        },
    )
    .await
    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    Ok(response.map(|bytes| serde_json::from_slice(&bytes).unwrap()))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn live_broker_redelivery_and_retry_preserve_single_settlement_and_notification(
) -> anyhow::Result<()> {
    use async_nats::jetstream::AckKind;
    use durable_nats::store::load_state_direct;
    use futures::StreamExt;
    use testcontainers::core::{IntoContainerPort, WaitFor};
    use testcontainers::{GenericImage, ImageExt};
    use trogon_nats::test_support::{published_port, start_tied};

    const PARENT_SUBJECT: &str = "workers.live.parent";

    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nc = {
        let __nats_address = format!("nats://127.0.0.1:{port}");
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let consumer = durable_nats::stream::subscribe(&js, &[0])
        .await?
        .pop()
        .unwrap();

    let base_now = chrono::Utc::now().timestamp_millis();
    let clock = ServerClock::with_local_source(move || base_now);
    let parent = task_create_req(
        ORIGIN,
        PARENT,
        "parent-worker",
        600_000,
        base_now + 600_000,
        &format!("nats://{PARENT_SUBJECT}"),
    );
    assert_eq!(
        status_of(
            &live_execute(&nc, &js, &kv, &clock, &parent, base_now)
                .await?
                .unwrap()
        ),
        200
    );
    let child = task_create_req(
        ORIGIN,
        CHILD,
        WORKER_1,
        600_000,
        base_now + 600_000,
        "nats://workers.live.child",
    );
    assert_eq!(
        status_of(
            &live_execute(&nc, &js, &kv, &clock, &child, base_now + 1)
                .await?
                .unwrap()
        ),
        200
    );
    let suspend = task_suspend_req(ORIGIN, PARENT, 1, CHILD);
    assert_eq!(
        status_of(
            &live_execute(&nc, &js, &kv, &clock, &suspend, base_now + 2)
                .await?
                .unwrap()
        ),
        200
    );

    let mut notifications = nc.subscribe(PARENT_SUBJECT).await?;
    nc.flush().await?;
    let settle = task_fulfill_req(
        ORIGIN,
        "live-same-settlement",
        CHILD,
        1,
        "resolved",
        "live-committed",
    );
    let reply_subject = format!("_INBOX.fault-intersection-lost-{}", std::process::id());
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Workflow-Reply-To", reply_subject.as_str());
    nc.publish_with_headers(
        durable_nats::stream::publish_subject(ORIGIN),
        headers,
        serde_json::to_vec(&settle)?.into(),
    )
    .await?;
    nc.flush().await?;

    let mut deliveries = consumer.messages().await?;
    let first_delivery = tokio::time::timeout(Duration::from_secs(10), deliveries.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("request consumer closed"))??;
    let first_info = first_delivery
        .info()
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    assert_eq!(first_info.delivered, 1);
    let first_sequence = first_info.stream_sequence;
    let first_request: RawRequest = serde_json::from_slice(&first_delivery.payload)?;
    assert_eq!(first_request.head.corr_id, "live-same-settlement");
    assert_eq!(first_request.data.get(), settle.data.get());

    let first_response = live_execute(&nc, &js, &kv, &clock, &first_request, base_now + 3)
        .await?
        .unwrap();
    assert_eq!(status_of(&first_response), 200, "{first_response}");
    let mut effect_ledger = EffectLedger::default();
    nc.publish(
        reply_subject.clone(),
        serde_json::to_vec(&first_response)?.into(),
    )
    .await?;
    nc.flush().await?;
    effect_ledger
        .faults
        .insert(FaultPoint::SettlementReplyDropped);
    let (_, committed_revision) = load_state_direct(&kv, ORIGIN).await?.unwrap();

    let notification = tokio::time::timeout(Duration::from_secs(10), notifications.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("notification subscription closed"))?;
    let notification: Value = serde_json::from_slice(&notification.payload)?;
    assert_eq!(notification["kind"], "execute");
    assert_eq!(notification["data"]["task"]["id"], PARENT);
    effect_ledger.messages.push(OutgoingMessage {
        key: format!("execute:{PARENT}"),
        address: PARENT_SUBJECT.to_owned(),
        headers: None,
        message: serde_json::value::RawValue::from_string(notification.to_string()).unwrap(),
        confirm: false,
        lease: None,
    });

    first_delivery
        .ack_with(AckKind::Nak(None))
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;

    let retried = live_execute(&nc, &js, &kv, &clock, &settle, base_now + 4)
        .await?
        .unwrap();
    assert_eq!(status_of(&retried), 409, "{retried}");
    effect_ledger
        .faults
        .insert(FaultPoint::CallerRetryProcessed);

    let redelivered = tokio::time::timeout(Duration::from_secs(10), deliveries.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("request consumer closed"))??;
    let redelivered_info = redelivered
        .info()
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    assert!(redelivered_info.delivered >= 2);
    assert_eq!(redelivered_info.stream_sequence, first_sequence);
    effect_ledger
        .faults
        .insert(FaultPoint::BrokerRedeliveryObserved);
    let redelivered_request: RawRequest = serde_json::from_slice(&redelivered.payload)?;
    assert_eq!(redelivered_request.data.get(), settle.data.get());
    let redelivery_response =
        live_execute(&nc, &js, &kv, &clock, &redelivered_request, base_now + 5)
            .await?
            .unwrap();
    assert_eq!(
        status_of(&redelivery_response),
        409,
        "{redelivery_response}"
    );
    effect_ledger.faults.insert(FaultPoint::RedeliveryProcessed);
    redelivered
        .ack()
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;

    assert!(
        tokio::time::timeout(Duration::from_millis(300), notifications.next())
            .await
            .is_err(),
        "redelivery or caller retry published a second parent notification"
    );

    let read = live_execute(
        &nc,
        &js,
        &kv,
        &clock,
        &promise_get_req(ORIGIN, CHILD),
        base_now + 6,
    )
    .await?
    .unwrap();
    assert_eq!(status_of(&read), 200, "{read}");
    assert_eq!(read["data"]["promise"]["state"], "resolved");
    assert_eq!(read["data"]["promise"]["value"]["data"], "live-committed");

    let (stored, revision) = load_state_direct(&kv, ORIGIN).await?.unwrap();
    assert_eq!(revision, committed_revision);
    assert_eq!(stored.promises[CHILD].state, "resolved");
    assert_eq!(
        stored.promises[CHILD].value.data.as_deref(),
        Some("live-committed")
    );
    assert_eq!(stored.tasks[CHILD].state, "fulfilled");
    assert_eq!(stored.tasks[CHILD].version, 1);
    assert_eq!(stored.tasks[PARENT].state, "pending");
    assert_eq!(stored.tasks[PARENT].resumes, vec![CHILD.to_owned()]);
    assert!(stored.messages.is_empty());
    assert!(stored.timeouts.is_empty());
    assert_eq!(effect_ledger.messages.len(), 1);
    assert_eq!(effect_ledger.messages[0].key, format!("execute:{PARENT}"));
    for fault in [
        FaultPoint::SettlementReplyDropped,
        FaultPoint::CallerRetryProcessed,
        FaultPoint::BrokerRedeliveryObserved,
        FaultPoint::RedeliveryProcessed,
    ] {
        assert!(
            effect_ledger.faults.contains(&fault),
            "missing fault {fault:?}"
        );
    }
    Ok(())
}
