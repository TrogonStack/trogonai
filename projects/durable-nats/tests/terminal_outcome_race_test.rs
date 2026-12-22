//! Terminal outcome races across workers, transports, and recovery.
//!
//! The deterministic tests drive the shared execution pipeline with an
//! in-memory CAS store. The ignored live test starts the real NATS and
//! Connect-RPC transports against a broker.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use durable_nats::clock::ServerClock;
use durable_nats::debug::DebugMode;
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

const ORIGIN: &str = "terminal-race-origin";
const PARENT: &str = "parent";
const CHILD: &str = "child";
const BRANCH: &str = "run";

#[derive(Clone, Copy)]
enum SaveFault {
    BeforeCommit,
    LostAck,
}

#[derive(Default)]
struct MemIo {
    fault: Mutex<Option<SaveFault>>,
    conflicts: AtomicUsize,
    store: Mutex<HashMap<String, (OriginState, u64)>>,
    save_calls: AtomicUsize,
    publish_failures: AtomicUsize,
    fail_clear_after_send: AtomicBool,
    published_messages: Mutex<Vec<OutgoingMessage>>,
    published_timeouts: Mutex<Vec<OutgoingTimeout>>,
    race_gate: Mutex<Option<Arc<tokio::sync::Barrier>>>,
    race_gate_slots: AtomicUsize,
}

impl MemIo {
    fn arm_race_gate(&self) {
        *self.race_gate.lock().unwrap() = Some(Arc::new(tokio::sync::Barrier::new(2)));
        self.race_gate_slots.store(2, Ordering::SeqCst);
    }

    fn take_race_slot(&self) -> Option<Arc<tokio::sync::Barrier>> {
        let gate = self.race_gate.lock().unwrap().clone()?;
        self.race_gate_slots
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |slots| {
                slots.checked_sub(1)
            })
            .ok()?;
        Some(gate)
    }

    fn execute_publishes_for(&self, task_id: &str) -> usize {
        let key = format!("execute:{task_id}");
        self.published_messages
            .lock()
            .unwrap()
            .iter()
            .filter(|message| message.key == key)
            .count()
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
        if let Some(gate) = self.take_race_slot() {
            gate.wait().await;
        }
        self.save_calls.fetch_add(1, Ordering::SeqCst);
        let fault = self.fault.lock().unwrap().take();
        if matches!(fault, Some(SaveFault::BeforeCommit)) {
            return Err(StoreError::Kv("save failed before commit".into()));
        }
        let mut store = self.store.lock().unwrap();
        let current_revision = store
            .get(origin)
            .map(|(_, revision)| *revision)
            .unwrap_or(0);
        if current_revision != revision {
            self.conflicts.fetch_add(1, Ordering::SeqCst);
            return Err(StoreError::CasConflict);
        }
        let next_revision = revision + 1;
        store.insert(origin.to_owned(), (state.clone(), next_revision));
        if matches!(fault, Some(SaveFault::LostAck)) {
            return Err(StoreError::Kv("save acknowledgement lost".into()));
        }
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
        if self
            .publish_failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |failures| {
                failures.checked_sub(1)
            })
            .is_ok()
        {
            anyhow::bail!("injected publish failure");
        }
        self.published_messages
            .lock()
            .unwrap()
            .extend(messages.iter().cloned());
        if !messages.is_empty() && self.fail_clear_after_send.swap(false, Ordering::SeqCst) {
            *self.fault.lock().unwrap() = Some(SaveFault::BeforeCommit);
        }
        Ok(())
    }

    async fn publish_timeouts(&self, timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        self.published_timeouts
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

fn task_create_req(
    origin: &str,
    id: &str,
    pid: &str,
    ttl: i64,
    timeout_at: i64,
    branch: &str,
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
                    "tags": {
                        "workflow:target": "nats://workers/main",
                        "workflow:branch": branch,
                    },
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

fn task_timeout_req(origin: &str, id: &str, version: i32, timeout_at: i64) -> RawRequest {
    request_for(
        origin,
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

fn task_suspend_req(origin: &str, awaiter: &str, version: i32, awaited: &str) -> RawRequest {
    request_for(
        origin,
        "task.suspend",
        "suspend-parent",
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

fn task_get_req(origin: &str, id: &str) -> RawRequest {
    request_for(origin, "task.get", "get-task", json!({"id": id}))
}

async fn try_execute(
    io: &MemIo,
    cache: &mut Cache,
    req: &RawRequest,
    now: i64,
    publish_outbox: bool,
) -> Result<Option<Value>, durable_nats::pipeline::ExecuteError> {
    let clock = ServerClock::process();
    let recovery = OutboxRecovery::new();
    let response = execute_request_with_io(
        io,
        None,
        cache,
        ORIGIN,
        req,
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
    .await?;
    Ok(response.map(|bytes| serde_json::from_slice(&bytes).unwrap()))
}

async fn execute(
    io: &MemIo,
    cache: &mut Cache,
    req: &RawRequest,
    now: i64,
    publish_outbox: bool,
) -> Option<Value> {
    try_execute(io, cache, req, now, publish_outbox)
        .await
        .unwrap()
}

fn status_of(response: &Value) -> i64 {
    response["head"]["status"].as_i64().unwrap()
}

async fn create_task(
    io: &MemIo,
    cache: &mut Cache,
    id: &str,
    pid: &str,
    now: i64,
    branch: &str,
) -> i64 {
    let response = execute(
        io,
        cache,
        &task_create_req(ORIGIN, id, pid, 5_000, 60_000, branch),
        now,
        true,
    )
    .await
    .unwrap();
    assert_eq!(status_of(&response), 200, "{response}");
    assert_eq!(response["data"]["task"]["version"], 1);
    cache[ORIGIN].state.tasks[id].timeout_at.unwrap()
}

async fn take_over(io: &MemIo, cache: &mut Cache, id: &str, deadline: i64, now: i64) -> i32 {
    let timeout = task_timeout_req(ORIGIN, id, 1, deadline);
    assert!(execute(io, cache, &timeout, deadline, true).await.is_none());
    let acquired = execute(
        io,
        cache,
        &task_acquire_req(ORIGIN, id, 1, "worker-2", 5_000),
        now,
        true,
    )
    .await
    .unwrap();
    assert_eq!(status_of(&acquired), 200, "{acquired}");
    acquired["data"]["task"]["version"].as_i64().unwrap() as i32
}

async fn setup_parent_and_child(io: &MemIo, cache: &mut Cache) {
    create_task(io, cache, PARENT, "parent-worker", 1_000, BRANCH).await;
    create_task(io, cache, CHILD, "worker-1", 1_010, BRANCH).await;
    let suspended = execute(
        io,
        cache,
        &task_suspend_req(ORIGIN, PARENT, 1, CHILD),
        1_020,
        true,
    )
    .await
    .unwrap();
    assert_eq!(status_of(&suspended), 200, "{suspended}");
    assert_eq!(cache[ORIGIN].state.tasks[PARENT].state, "suspended");
    assert!(cache[ORIGIN].state.messages.is_empty());
    assert!(cache[ORIGIN].state.timeouts.is_empty());
}

#[derive(Debug, PartialEq, Eq)]
struct TerminalEffects {
    terminal_promises: usize,
    fulfilled_tasks: usize,
    callback_registrations: usize,
    message_keys: Vec<String>,
    timeout_effects: Vec<(String, String)>,
    parent_state: String,
    parent_resumes: Vec<String>,
    parent_notifications: usize,
}

impl TerminalEffects {
    fn capture(state: &OriginState) -> Self {
        let mut message_keys: Vec<String> = state
            .messages
            .iter()
            .map(|message| message.key.clone())
            .collect();
        message_keys.sort();
        let mut timeout_effects: Vec<(String, String)> = state
            .timeouts
            .iter()
            .map(|timeout| (timeout.op.clone(), timeout.subject.clone()))
            .collect();
        timeout_effects.sort();
        let parent = &state.tasks[PARENT];
        Self {
            terminal_promises: state
                .promises
                .values()
                .filter(|promise| promise.is_settled())
                .count(),
            fulfilled_tasks: state
                .tasks
                .values()
                .filter(|task| task.state == "fulfilled")
                .count(),
            callback_registrations: state.callbacks.values().map(Vec::len).sum(),
            message_keys,
            timeout_effects,
            parent_state: parent.state.clone(),
            parent_resumes: parent.resumes.clone(),
            parent_notifications: state
                .messages
                .iter()
                .filter(|message| message.key == format!("execute:{PARENT}"))
                .count(),
        }
    }
}

async fn parent_terminal_effects(raced: bool) -> (TerminalEffects, Value) {
    let io = MemIo::default();
    let mut cache = Cache::new();
    setup_parent_and_child(&io, &mut cache).await;

    if raced {
        let first = task_fulfill_req(ORIGIN, "race-a", CHILD, 1, "resolved", "A");
        let second = task_fulfill_req(ORIGIN, "race-b", CHILD, 1, "resolved", "B");
        let mut first_cache = Cache::new();
        let mut second_cache = Cache::new();
        io.arm_race_gate();
        let (first, second) = tokio::join!(
            execute(&io, &mut first_cache, &first, 2_000, false),
            execute(&io, &mut second_cache, &second, 2_000, false)
        );
        let statuses = [status_of(&first.unwrap()), status_of(&second.unwrap())];
        assert!(statuses.contains(&200), "{statuses:?}");
        assert!(statuses.contains(&409), "{statuses:?}");
    } else {
        let fulfill = task_fulfill_req(ORIGIN, "baseline", CHILD, 1, "resolved", "A");
        let response = execute(&io, &mut cache, &fulfill, 2_000, false)
            .await
            .unwrap();
        assert_eq!(status_of(&response), 200, "{response}");
    }

    let stored = io.store.lock().unwrap();
    let (state, _) = stored.get(ORIGIN).unwrap();
    let promise = state.promises[CHILD].to_promise();
    (
        TerminalEffects::capture(state),
        serde_json::to_value(promise).unwrap(),
    )
}

#[tokio::test]
async fn concurrent_fulfill_proposals_commit_exactly_once() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let deadline = create_task(&io, &mut cache, "raced-task", "worker-1", 1_000, BRANCH).await;
    let version = take_over(&io, &mut cache, "raced-task", deadline, 6_100).await;
    assert_eq!(version, 2);

    let first = task_fulfill_req(ORIGIN, "race-a", "raced-task", version, "resolved", "A");
    let second = task_fulfill_req(ORIGIN, "race-b", "raced-task", version, "resolved", "B");
    let mut first_cache = Cache::new();
    let mut second_cache = Cache::new();
    io.arm_race_gate();
    let (first, second) = tokio::join!(
        execute(&io, &mut first_cache, &first, 6_200, false),
        execute(&io, &mut second_cache, &second, 6_200, false)
    );
    let first = first.unwrap();
    let second = second.unwrap();
    let winner = match (status_of(&first), status_of(&second)) {
        (200, 409) => &first,
        (409, 200) => &second,
        statuses => panic!("expected one committed winner and one fence: {statuses:?}"),
    };

    let stored = io.store.lock().unwrap();
    let (state, _) = stored.get(ORIGIN).unwrap();
    let committed = state.promises["raced-task"].to_promise();
    assert_eq!(
        serde_json::to_value(committed).unwrap(),
        winner["data"]["promise"]
    );
    assert_eq!(
        state
            .promises
            .values()
            .filter(|promise| promise.is_settled())
            .count(),
        1
    );
}

#[tokio::test]
async fn lease_takeover_resolve_reject_race_fences_the_previous_worker() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let deadline = create_task(&io, &mut cache, "raced-task", "worker-1", 1_000, BRANCH).await;
    let version = take_over(&io, &mut cache, "raced-task", deadline, 6_100).await;

    let stale = task_fulfill_req(ORIGIN, "stale", "raced-task", 1, "resolved", "old");
    let current = task_fulfill_req(ORIGIN, "current", "raced-task", version, "rejected", "new");
    let mut stale_cache = Cache::new();
    let mut current_cache = Cache::new();
    let (stale, current) = tokio::join!(
        execute(&io, &mut stale_cache, &stale, 6_200, false),
        execute(&io, &mut current_cache, &current, 6_200, false)
    );
    let stale = stale.unwrap();
    let current = current.unwrap();
    assert_eq!(status_of(&stale), 409, "{stale}");
    assert_eq!(status_of(&current), 200, "{current}");

    let stored = io.store.lock().unwrap();
    let (state, _) = stored.get(ORIGIN).unwrap();
    assert_eq!(state.promises["raced-task"].state, "rejected");
    assert_eq!(
        state.promises["raced-task"].value.data.as_deref(),
        Some("new")
    );
}

#[tokio::test]
async fn lost_winning_reply_retry_is_fenced_and_read_recovers_the_outcome() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let deadline = create_task(&io, &mut cache, "raced-task", "worker-1", 1_000, BRANCH).await;
    let version = take_over(&io, &mut cache, "raced-task", deadline, 6_100).await;
    let fulfill = task_fulfill_req(
        ORIGIN,
        "same-identity",
        "raced-task",
        version,
        "resolved",
        "A",
    );

    let winning_reply = execute(&io, &mut cache, &fulfill, 6_200, false).await;
    drop(winning_reply);
    let committed_revision = io.store.lock().unwrap().get(ORIGIN).unwrap().1;

    let retry = execute(&io, &mut cache, &fulfill, 6_200, false)
        .await
        .unwrap();
    assert_eq!(status_of(&retry), 409, "{retry}");

    let read = execute(
        &io,
        &mut cache,
        &promise_get_req(ORIGIN, "raced-task"),
        6_200,
        false,
    )
    .await
    .unwrap();
    assert_eq!(status_of(&read), 200, "{read}");
    assert_eq!(read["data"]["promise"]["state"], "resolved");
    assert_eq!(read["data"]["promise"]["value"]["data"], "A");
    assert_eq!(
        io.store.lock().unwrap().get(ORIGIN).unwrap().1,
        committed_revision,
        "the retry and recovery read must not commit another transition"
    );
}

#[tokio::test]
async fn race_terminal_effects_match_an_uncontested_completion() {
    let (baseline, baseline_promise) = parent_terminal_effects(false).await;
    let (raced, raced_promise) = parent_terminal_effects(true).await;

    assert_eq!(raced, baseline);
    assert_eq!(raced.terminal_promises, 1);
    assert_eq!(raced.fulfilled_tasks, 1);
    assert_eq!(raced.callback_registrations, 0);
    assert_eq!(raced.parent_state, "pending");
    assert_eq!(raced.parent_resumes, vec![CHILD.to_owned()]);
    assert_eq!(raced.parent_notifications, 1);
    assert_eq!(baseline_promise["state"], "resolved");
    assert_eq!(raced_promise["state"], "resolved");
    assert!(
        matches!(raced_promise["value"]["data"].as_str(), Some("A" | "B")),
        "{raced_promise}"
    );
}

#[tokio::test]
async fn recovery_after_process_loss_publishes_the_parent_resume_once() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    setup_parent_and_child(&io, &mut cache).await;
    let published_before = io.execute_publishes_for(PARENT);
    // The state CAS is durable before this publish fails, matching a process
    // lost after its commit and before its outbox delivery.
    io.publish_failures.store(1, Ordering::SeqCst);

    let fulfill = task_fulfill_req(ORIGIN, "winner", CHILD, 1, "resolved", "A");
    let response = execute(&io, &mut cache, &fulfill, 2_000, true)
        .await
        .unwrap();
    assert_eq!(status_of(&response), 200, "{response}");
    drop(cache);
    assert_eq!(
        io.execute_publishes_for(PARENT),
        published_before,
        "the failed post-commit publish must not deliver the parent resume"
    );

    {
        let stored = io.store.lock().unwrap();
        let (state, _) = stored.get(ORIGIN).unwrap();
        assert_eq!(
            state
                .messages
                .iter()
                .filter(|message| message.key == format!("execute:{PARENT}"))
                .count(),
            1,
            "the committed parent notification must survive the lost process"
        );
    }

    let recovery = OutboxRecovery::new();
    recovery.schedule(ORIGIN);
    let clock = ServerClock::process();
    let debug_mode = DebugMode::default();
    let (_stop_tx, stop_rx) = tokio::sync::watch::channel(true);
    let wait_for_empty = async {
        loop {
            let empty = io
                .store
                .lock()
                .unwrap()
                .get(ORIGIN)
                .is_some_and(|(state, _)| state.messages.is_empty() && state.timeouts.is_empty());
            if empty {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        _ = recovery.run(&io, &clock, &debug_mode, stop_rx) => {
            panic!("recovery stopped before publishing the committed outbox")
        }
        _ = wait_for_empty => {}
        _ = tokio::time::sleep(Duration::from_secs(5)) => {
            panic!("recovery did not publish the committed outbox")
        }
    }
    assert_eq!(
        io.execute_publishes_for(PARENT),
        published_before + 1,
        "restart must publish one parent resume"
    );

    let mut restarted_cache = Cache::new();
    assert_eq!(
        flush_outbox(&io, &mut restarted_cache, ORIGIN, &clock).await,
        OutboxStatus::Empty
    );
    assert_eq!(
        io.execute_publishes_for(PARENT),
        published_before + 1,
        "a later recovery pass must not publish the parent resume again"
    );
}

#[tokio::test]
async fn parent_replay_reads_the_same_winning_child_outcome() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    setup_parent_and_child(&io, &mut cache).await;

    let first = task_fulfill_req(ORIGIN, "replay-a", CHILD, 1, "resolved", "A");
    let second = task_fulfill_req(ORIGIN, "replay-b", CHILD, 1, "resolved", "B");
    let mut first_cache = Cache::new();
    let mut second_cache = Cache::new();
    io.arm_race_gate();
    let (first, second) = tokio::join!(
        execute(&io, &mut first_cache, &first, 2_000, false),
        execute(&io, &mut second_cache, &second, 2_000, false)
    );
    let statuses = [status_of(&first.unwrap()), status_of(&second.unwrap())];
    assert!(statuses.contains(&200), "{statuses:?}");
    assert!(statuses.contains(&409), "{statuses:?}");

    let (committed_state, committed_value) = {
        let stored = io.store.lock().unwrap();
        let (state, _) = stored.get(ORIGIN).unwrap();
        let child = &state.promises[CHILD];
        assert_eq!(state.tasks[PARENT].resumes, vec![CHILD.to_owned()]);
        (child.state.clone(), child.value.clone())
    };

    let replay = execute(
        &io,
        &mut cache,
        &task_acquire_req(ORIGIN, PARENT, 1, "parent-worker-2", 5_000),
        2_100,
        false,
    )
    .await
    .unwrap();
    assert_eq!(status_of(&replay), 200, "{replay}");
    let replayed_child = replay["data"]["preload"]
        .as_array()
        .unwrap()
        .iter()
        .find(|promise| promise["id"] == CHILD)
        .unwrap_or_else(|| panic!("parent replay did not preload the child: {replay}"));
    assert_eq!(replayed_child["state"], committed_state.as_str());
    assert_eq!(
        replayed_child["value"],
        serde_json::to_value(committed_value).unwrap()
    );
}

fn random_hex(bytes: usize) -> String {
    use rand::RngCore;

    let mut value = vec![0_u8; bytes];
    rand::thread_rng().fill_bytes(&mut value);
    value.iter().map(|byte| format!("{byte:02x}")).collect()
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
async fn live_nats_and_connect_reads_return_the_same_winner() -> anyhow::Result<()> {
    use testcontainers::core::{IntoContainerPort, WaitFor};
    use testcontainers::{GenericImage, ImageExt};
    use tokio::sync::{oneshot, watch};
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
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = http_listener.local_addr()?;
    drop(http_listener);

    let (shutdown_tx, shutdown_rx) = watch::channel(true);
    let (nats_ready_tx, nats_ready_rx) = oneshot::channel();
    let (http_ready_tx, http_ready_rx) = oneshot::channel();
    let nats_server = tokio::spawn(durable_nats::server::serve_with_debug_flag(
        shutdown_rx.clone(),
        nc.clone(),
        js.clone(),
        nats_url,
        TASK_RETRY_TTL,
        1,
        vec![],
        false,
        DebugMode::default(),
        Some(nats_ready_tx),
    ));
    let http_server = tokio::spawn(durable_nats::connectrpc::serve_connectrpc_with_debug_flag(
        http_addr,
        nc.clone(),
        js,
        kv,
        shutdown_rx,
        DebugMode::default(),
        TASK_RETRY_TTL,
        Some(http_ready_tx),
    ));
    tokio::time::timeout(Duration::from_secs(10), nats_ready_rx).await??;
    tokio::time::timeout(Duration::from_secs(10), http_ready_rx).await??;

    let origin = format!("terminal-race-{}", random_hex(6));
    let task_id = "raced-task";
    let timeout_at = chrono::Utc::now().timestamp_millis() + 600_000;
    let created = live_send(
        &nc,
        &task_create_req(&origin, task_id, "worker-1", 1_000, timeout_at, BRANCH),
    )
    .await?;
    assert_eq!(status_of(&created), 200, "{created}");
    assert_eq!(created["data"]["task"]["version"], 1);

    let mut pending = false;
    let mut last_task = Value::Null;
    for _ in 0..200 {
        last_task = live_send(&nc, &task_get_req(&origin, task_id)).await?;
        if last_task["data"]["task"]["state"] == "pending" {
            pending = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(pending, "task lease was not taken over: {last_task}");

    let acquired = live_send(
        &nc,
        &task_acquire_req(&origin, task_id, 1, "worker-2", 30_000),
    )
    .await?;
    assert_eq!(status_of(&acquired), 200, "{acquired}");
    assert_eq!(acquired["data"]["task"]["version"], 2);

    let stale = task_fulfill_req(&origin, "live-stale", task_id, 1, "resolved", "stale");
    let current = task_fulfill_req(&origin, "live-current", task_id, 2, "resolved", "A");
    let (stale, current) = tokio::join!(live_send(&nc, &stale), live_send(&nc, &current));
    let stale = stale?;
    let current = current?;
    assert_eq!(status_of(&stale), 409, "{stale}");
    assert_eq!(status_of(&current), 200, "{current}");
    assert_eq!(current["data"]["promise"]["value"]["data"], "A");

    let nats_read = live_send(&nc, &promise_get_req(&origin, task_id)).await?;
    assert_eq!(status_of(&nats_read), 200, "{nats_read}");
    assert_eq!(nats_read["data"]["promise"]["state"], "resolved");
    assert_eq!(nats_read["data"]["promise"]["value"]["data"], "A");

    let response = reqwest::Client::new()
        .post(format!(
            "http://{http_addr}/durable_nats.v1.PromiseService/Get"
        ))
        .json(&json!({"origin": origin, "id": task_id}))
        .send()
        .await?;
    let http_status = response.status();
    let connect_read: Value = response.json().await?;
    assert_eq!(http_status.as_u16(), 200, "{connect_read}");
    assert_eq!(connect_read["promise"]["state"], "resolved");
    assert_eq!(connect_read["promise"]["value"]["data"], "A");

    shutdown_tx.send(false)?;
    let nats_result = tokio::time::timeout(Duration::from_secs(10), nats_server).await??;
    nats_result?;
    let http_result = tokio::time::timeout(Duration::from_secs(10), http_server).await??;
    http_result?;
    Ok(())
}

async fn pending_with_listener(io: &MemIo) -> Cache {
    let mut cache = Cache::new();
    for (kind, data) in [
        (
            "promise.create",
            json!({"id":"p","timeoutAt":15,"tags":{"workflow:external":"true"}}),
        ),
        (
            "promise.register_listener",
            json!({"awaited":"p","address":"nats://listener"}),
        ),
    ] {
        let response = execute(
            io,
            &mut cache,
            &request_for(ORIGIN, kind, kind, data),
            10,
            true,
        )
        .await
        .unwrap();
        assert_eq!(status_of(&response), 200, "{response}");
    }
    assert!(io.published_messages.lock().unwrap().is_empty());
    cache
}

async fn read_p(io: &MemIo, cache: &mut Cache, now: i64) -> Value {
    let reply = execute(io, cache, &promise_get_req(ORIGIN, "p"), now, false)
        .await
        .unwrap();
    assert_eq!(status_of(&reply), 200);
    reply["data"]["promise"].clone()
}

fn assert_unblock(message: &OutgoingMessage, winner: &Value) {
    assert_eq!(message.key, "unblock:p:nats://listener");
    assert_eq!(message.address, "nats://listener");
    assert!(!message.confirm);
    let wire: Value = serde_json::from_str(message.message.get()).unwrap();
    assert_eq!(wire["kind"], "unblock");
    assert_eq!(&wire["data"]["promise"], winner);
}

async fn assert_recovery_complete(io: &MemIo, winner: &Value, sends: usize) {
    let revision = {
        let store = io.store.lock().unwrap();
        let (state, revision) = &store[ORIGIN];
        assert_eq!(state.last_settlement_seq, 1);
        assert_eq!(
            &serde_json::to_value(state.promises["p"].to_promise()).unwrap(),
            winner
        );
        assert!(state.listeners.is_empty());
        assert!(state.messages.is_empty());
        assert!(state.timeouts.is_empty());
        *revision
    };
    let later = ServerClock::with_local_source(|| i64::MAX / 2);
    assert_eq!(
        flush_outbox(io, &mut Cache::new(), ORIGIN, &later).await,
        OutboxStatus::Empty
    );
    assert_eq!(io.store.lock().unwrap()[ORIGIN].1, revision);
    let published = io.published_messages.lock().unwrap();
    assert_eq!(published.len(), sends);
    for message in published.iter() {
        assert_unblock(message, winner);
        assert_eq!(message.message.get(), published[0].message.get());
    }
}

#[tokio::test]
async fn a_slow_cached_engine_observes_the_committed_timeout() {
    let io = MemIo::default();
    let mut a = pending_with_listener(&io).await;
    let mut b = Cache::new();
    assert_eq!(read_p(&io, &mut b, 10).await["state"], "pending");
    assert!(b[ORIGIN].state.promises["p"].is_pending());
    let terminal = read_p(&io, &mut a, 20).await;
    assert_eq!(terminal["state"], "rejected_timedout");
    assert_eq!(terminal["settledAt"], 15);
    assert_eq!(terminal["settlementSeq"], 1);
    for now in [10, 15, 20] {
        assert_eq!(read_p(&io, &mut b, now).await, terminal);
        assert_eq!(read_p(&io, &mut a, now).await, terminal);
    }
}

#[tokio::test]
async fn failed_timeout_save_evicts_the_attempt_and_publishes_nothing() {
    let io = MemIo::default();
    let mut cache = pending_with_listener(&io).await;
    *io.fault.lock().unwrap() = Some(SaveFault::BeforeCommit);
    let result = try_execute(&io, &mut cache, &promise_get_req(ORIGIN, "p"), 20, true).await;
    assert!(matches!(
        result,
        Err(durable_nats::pipeline::ExecuteError::Save(_))
    ));
    assert!(!cache.contains_key(ORIGIN));
    assert!(io.published_messages.lock().unwrap().is_empty());
    assert_eq!(read_p(&io, &mut Cache::new(), 10).await["state"], "pending");
    assert_eq!(read_p(&io, &mut Cache::new(), 20).await["settlementSeq"], 1);
}

#[tokio::test]
async fn timeout_survives_lost_save_ack_and_lost_client_reply() {
    for lose_ack in [true, false] {
        let io = MemIo::default();
        let mut cache = pending_with_listener(&io).await;
        if lose_ack {
            *io.fault.lock().unwrap() = Some(SaveFault::LostAck);
        } else {
            io.publish_failures.store(1, Ordering::SeqCst);
        }
        let result = try_execute(&io, &mut cache, &promise_get_req(ORIGIN, "p"), 20, true).await;
        if lose_ack {
            assert!(matches!(
                result,
                Err(durable_nats::pipeline::ExecuteError::Save(_))
            ));
            assert!(!cache.contains_key(ORIGIN));
        } else {
            let reply = result.unwrap().unwrap();
            assert_eq!(status_of(&reply), 200);
            drop(reply);
        }
        drop(cache);
        let committed = {
            let store = io.store.lock().unwrap();
            let state = &store[ORIGIN].0;
            assert_eq!(state.messages.len(), 1);
            serde_json::to_value(state.promises["p"].to_promise()).unwrap()
        };
        assert_eq!(committed["state"], "rejected_timedout");
        assert_eq!(committed["settledAt"], 15);
        assert_eq!(committed["settlementSeq"], 1);
        assert!(io.published_messages.lock().unwrap().is_empty());
        let mut replacement = Cache::new();
        assert_eq!(read_p(&io, &mut replacement, 20).await, committed);
        let later = ServerClock::with_local_source(|| i64::MAX / 2);
        assert_eq!(
            flush_outbox(&io, &mut replacement, ORIGIN, &later).await,
            OutboxStatus::Empty
        );
        assert_eq!(read_p(&io, &mut replacement, 10).await, committed);
        assert_recovery_complete(&io, &committed, 1).await;
    }
}

#[tokio::test]
async fn failed_clear_after_unblock_resends_the_same_settlement_at_lease_expiry() {
    let io = MemIo::default();
    let mut cache = pending_with_listener(&io).await;
    io.fail_clear_after_send.store(true, Ordering::SeqCst);
    let reply = execute(&io, &mut cache, &promise_get_req(ORIGIN, "p"), 20, true)
        .await
        .unwrap();
    assert_eq!(status_of(&reply), 200);
    let winner = &reply["data"]["promise"];
    assert_eq!(winner["state"], "rejected_timedout");
    assert_eq!(winner["settledAt"], 15);
    assert_eq!(winner["settlementSeq"], 1);
    assert!(!cache.contains_key(ORIGIN));
    let until = {
        let store = io.store.lock().unwrap();
        let state = &store[ORIGIN].0;
        assert!(state.listeners.is_empty());
        assert_eq!(state.messages.len(), 1);
        assert_unblock(&state.messages[0], winner);
        state.messages[0].lease.as_ref().unwrap().until
    };
    assert_eq!(io.published_messages.lock().unwrap().len(), 1);
    let mut replacement = Cache::new();
    let held = ServerClock::with_local_source(move || until - 1);
    assert_eq!(
        flush_outbox(&io, &mut replacement, ORIGIN, &held).await,
        OutboxStatus::Held
    );
    assert_eq!(io.published_messages.lock().unwrap().len(), 1);
    let expired = ServerClock::with_local_source(move || until);
    assert_eq!(
        flush_outbox(&io, &mut replacement, ORIGIN, &expired).await,
        OutboxStatus::Empty
    );
    assert_eq!(&read_p(&io, &mut replacement, 10).await, winner);
    assert_recovery_complete(&io, winner, 2).await;
}

#[tokio::test]
async fn timeout_and_settlement_each_win_one_forced_cas_order() {
    for timeout_first in [true, false] {
        let io = MemIo::default();
        let mut winner = pending_with_listener(&io).await;
        let mut loser = Cache::new();
        assert_eq!(read_p(&io, &mut loser, 10).await["state"], "pending");
        let get = promise_get_req(ORIGIN, "p");
        let settle = request_for(
            ORIGIN,
            "promise.settle",
            "settle",
            json!({
                "id":"p","state":"resolved","value":{"data":"winner"}
            }),
        );
        // A get starts from fresh state, so it cannot lose a CAS on a stale
        // cache. A later settle still dispatches timeouts at its own time and
        // runs on the stale cache, which forces the timeout side of the race.
        let late_settle = request_for(
            ORIGIN,
            "promise.settle",
            "late-settle",
            json!({
                "id":"p","state":"rejected","value":{"data":"late"}
            }),
        );
        let (first, second) = if timeout_first {
            ((&get, 20), (&settle, 14))
        } else {
            ((&settle, 14), (&late_settle, 20))
        };
        let won = execute(&io, &mut winner, first.0, first.1, true)
            .await
            .unwrap();
        let lost = execute(&io, &mut loser, second.0, second.1, true)
            .await
            .unwrap();
        assert_eq!(io.conflicts.load(Ordering::SeqCst), 1);
        let expected = &won["data"]["promise"];
        assert_eq!(
            expected["state"],
            if timeout_first {
                "rejected_timedout"
            } else {
                "resolved"
            }
        );
        assert_eq!(expected["settledAt"], if timeout_first { 15 } else { 14 });
        assert_eq!(expected["settlementSeq"], 1);
        if !timeout_first {
            assert_eq!(expected["value"]["data"], "winner");
        }
        assert_eq!(&lost["data"]["promise"], expected);
        assert_eq!(&read_p(&io, &mut Cache::new(), 10).await, expected);
        assert_recovery_complete(&io, expected, 1).await;
    }
}
