//! Settled-run retention through the shared pipeline: thousands of short runs
//! on one origin must not exhaust the origin state budget, and a repeated
//! request for an evicted run still answers with the original outcome.

use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{execute_request_with_io, ExecuteOptions, PipelineIo};
use durable_nats::protocol::{OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, VERSION};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::retention::{configure, RetentionPolicy};
use durable_nats::store::{Cache, CacheEntry, OriginState, PayloadLimit, StoreError};
use serde_json::value::RawValue;

const ORIGIN: &str = "retention-origin";
const FAR: i64 = 4_000_000_000_000;

struct Io {
    store: Mutex<HashMap<String, (OriginState, u64)>>,
    limit: PayloadLimit,
    /// Saves that fit and still lose the CAS race.
    conflicts: AtomicIsize,
}

impl Io {
    fn new(max_payload: usize) -> Self {
        Io {
            store: Mutex::new(HashMap::new()),
            limit: PayloadLimit::from_max_payload(max_payload),
            conflicts: AtomicIsize::new(0),
        }
    }

    fn stored(&self) -> OriginState {
        self.store.lock().unwrap()[ORIGIN].0.clone()
    }
}

impl PipelineIo for Io {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        if cache.contains_key(origin) {
            return Ok(());
        }
        let store = self.store.lock().unwrap();
        let entry = match store.get(origin) {
            Some((state, revision)) => CacheEntry {
                state: state.clone(),
                revision: *revision,
            },
            None => CacheEntry {
                state: OriginState::new(origin),
                revision: 0,
            },
        };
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
        self.limit.check(&serde_json::to_vec(state)?)?;
        let mut store = self.store.lock().unwrap();
        let current = store.get(origin).map(|(_, r)| *r).unwrap_or(0);
        let injected = self.conflicts.fetch_sub(1, Ordering::SeqCst) > 0;
        if current != revision || injected {
            return Err(StoreError::CasConflict);
        }
        let new_rev = revision + 1;
        store.insert(origin.to_owned(), (state.clone(), new_rev));
        cache.insert(
            origin.to_owned(),
            CacheEntry {
                state: state.clone(),
                revision: new_rev,
            },
        );
        Ok(new_rev)
    }

    async fn publish_messages(&self, _: &[OutgoingMessage]) -> anyhow::Result<()> {
        Ok(())
    }

    async fn publish_timeouts(&self, _: &[OutgoingTimeout]) -> anyhow::Result<()> {
        Ok(())
    }
}

static CLOCK: std::sync::LazyLock<ServerClock> = std::sync::LazyLock::new(ServerClock::new);
static RECOVERY: std::sync::LazyLock<OutboxRecovery> =
    std::sync::LazyLock::new(OutboxRecovery::new);

fn install_policy() {
    configure(RetentionPolicy {
        window_ms: 1_000,
        receipt_ttl_ms: 86_400_000,
        max_receipts: 512,
        max_receipt_bytes: 512,
    });
}

fn request(kind: &str, data: serde_json::Value) -> RawRequest {
    RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: "c".to_owned(),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    }
}

async fn send(io: &Io, cache: &mut Cache, now: i64, req: RawRequest) -> serde_json::Value {
    let resp = execute_request_with_io(
        io,
        None,
        cache,
        ORIGIN,
        &req,
        ExecuteOptions {
            now,
            headers: None,
            debug: false,
            publish_outbox: true,
            server_url: "",
            retry_ttl: durable_nats::protocol::TASK_RETRY_TTL,
            clock: &CLOCK,
            recovery: &RECOVERY,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{} failed: {e}", req.kind))
    .expect("response");
    serde_json::from_slice(&resp).unwrap()
}

fn create(id: &str) -> RawRequest {
    request(
        "promise.create",
        serde_json::json!({
            "id": id,
            "timeoutAt": FAR,
            "param": {"data": "cGFyYW0="},
            "tags": {"workflow:target": "nats://workers.main"},
        }),
    )
}

fn settle(id: &str, data: &str) -> RawRequest {
    request(
        "promise.settle",
        serde_json::json!({"id": id, "state": "resolved", "value": {"data": data}}),
    )
}

fn get(id: &str) -> RawRequest {
    request("promise.get", serde_json::json!({ "id": id }))
}

fn status(resp: &serde_json::Value) -> i64 {
    resp["head"]["status"].as_i64().unwrap()
}

#[tokio::test]
async fn a_read_enforces_the_current_count_limit_before_answering() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache = Cache::new();
    send(&io, &mut cache, 1_000, create("old")).await;
    send(&io, &mut cache, 1_000, settle("old", "b2xk")).await;
    send(&io, &mut cache, 3_000, create("live")).await;

    // Simulate reopening an origin written with a larger receipt limit.
    {
        let mut store = io.store.lock().unwrap();
        let state = &mut store.get_mut(ORIGIN).unwrap().0;
        let mut receipt = state.receipts["old"].clone();
        for i in 0..512 {
            receipt.settlement_seq = Some(state.next_settlement_seq());
            state.receipts.insert(format!("later-{i}"), receipt.clone());
        }
    }
    cache.clear();
    assert_eq!(status(&send(&io, &mut cache, 3_001, get("old")).await), 404);
    assert_eq!(io.stored().receipts.len(), 512);
}

#[tokio::test]
async fn thousands_of_short_runs_on_one_origin_succeed() {
    install_policy();
    // The default broker payload is 1 MiB. A sixteenth of that makes the
    // unbounded state overflow after roughly 200 runs, so 2,000 runs prove
    // the bound without a slow test.
    let io = Io::new(65_536);
    let mut cache: Cache = HashMap::new();
    let runs = 2_000;
    for i in 0..runs {
        let now = 10_000 + i;
        let id = format!("run-{i}");
        let created = send(&io, &mut cache, now, create(&id)).await;
        assert_eq!(status(&created), 200, "create {id}");
        let settled = send(&io, &mut cache, now, settle(&id, "cmVzdWx0")).await;
        assert_eq!(status(&settled), 200, "settle {id}");
    }

    let state = io.stored();
    assert!(
        state.promises.len() < 1_100,
        "retained {} promises",
        state.promises.len()
    );
    assert!(state.receipts.len() <= 512);

    let last = format!("run-{}", runs - 1);
    let fetched = send(&io, &mut cache, 100_000, get(&last)).await;
    assert_eq!(status(&fetched), 200);
    assert_eq!(fetched["data"]["promise"]["state"], "resolved");
    assert_eq!(fetched["data"]["promise"]["value"]["data"], "cmVzdWx0");
}

#[tokio::test]
async fn repeated_start_of_an_evicted_run_returns_the_original_outcome() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    send(&io, &mut cache, 1_000, create("old")).await;
    send(&io, &mut cache, 1_000, settle("old", "b2xk")).await;
    // A later write past the window evicts it.
    send(&io, &mut cache, 50_000, create("newer")).await;
    let state = io.stored();
    assert!(!state.promises.contains_key("old"));
    assert!(state.receipts.contains_key("old"));

    let again = send(&io, &mut cache, 60_000, create("old")).await;
    assert_eq!(status(&again), 200);
    assert_eq!(again["data"]["promise"]["state"], "resolved");
    assert_eq!(again["data"]["promise"]["value"]["data"], "b2xk");
    assert!(
        !io.stored().promises.contains_key("old"),
        "a repeated start must not run the workflow again"
    );
}

#[tokio::test]
async fn an_evicted_run_whose_value_was_dropped_answers_already_settled() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    let big = "eA==".repeat(400);
    send(&io, &mut cache, 1_000, create("big")).await;
    send(&io, &mut cache, 1_000, settle("big", &big)).await;
    send(&io, &mut cache, 50_000, create("newer")).await;

    for req in [get("big"), create("big")] {
        let resp = send(&io, &mut cache, 60_000, req).await;
        assert_eq!(status(&resp), 410);
        assert!(resp["data"].as_str().unwrap().contains("already settled"));
    }
}

#[tokio::test]
async fn a_pending_run_is_never_evicted() {
    install_policy();
    let io = Io::new(65_536);
    let mut cache: Cache = HashMap::new();
    send(&io, &mut cache, 1_000, create("open")).await;
    for i in 0..600 {
        let id = format!("run-{i}");
        send(&io, &mut cache, 2_000 + i, create(&id)).await;
        send(&io, &mut cache, 2_000 + i, settle(&id, "cmVzdWx0")).await;
    }
    let state = io.stored();
    assert_eq!(state.promises["open"].state, "pending");
    assert!(state.tasks.contains_key("open"));
}

fn cancel(id: &str) -> RawRequest {
    request(
        "cancel.request",
        serde_json::json!({
            "id": id,
            "cancelId": format!("cancel-{id}"),
            "reason": {"version": 1, "code": "user_requested", "detail": "test"},
            "requester": "tester"
        }),
    )
}

#[tokio::test]
async fn runs_with_cancellation_records_are_left_untouched() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    send(&io, &mut cache, 1_000, create("canceled")).await;
    let canceled = send(&io, &mut cache, 1_000, cancel("canceled")).await;
    assert_eq!(status(&canceled), 200, "{canceled}");
    send(&io, &mut cache, 1_000, create("done")).await;
    send(&io, &mut cache, 1_000, settle("done", "b2s=")).await;
    let after = send(&io, &mut cache, 1_000, cancel("done")).await;
    assert_eq!(status(&after), 200, "{after}");

    for i in 0..20 {
        let id = format!("churn-{i}");
        send(&io, &mut cache, 100_000 + i * 100, create(&id)).await;
        send(&io, &mut cache, 100_000 + i * 100, settle(&id, "cmVzdWx0")).await;
    }
    let state = io.stored();
    // Ordinary settled runs past the window are gone.
    assert!(!state.promises.contains_key("churn-0"));
    assert!(state.receipts.contains_key("churn-0"));
    // Cancellation evidence keeps its run and has no receipt.
    for id in ["canceled", "done"] {
        assert!(state.promises.contains_key(id), "{id} promise");
        assert!(state.cancellations.contains_key(id), "{id} record");
        assert!(!state.receipts.contains_key(id), "{id} receipt");
    }
}

fn create_child(id: &str, parent: &str) -> RawRequest {
    request(
        "promise.create",
        serde_json::json!({
            "id": id,
            "timeoutAt": FAR,
            "param": {},
            "tags": {"workflow:target": "nats://workers.main", "workflow:parent": parent},
        }),
    )
}

#[tokio::test]
async fn a_late_create_under_an_evicted_run_does_not_start_it_again() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    send(&io, &mut cache, 1_000, create("r")).await;
    send(&io, &mut cache, 1_000, create_child("r.1", "r")).await;
    send(&io, &mut cache, 1_000, settle("r.1", "Yw==")).await;
    send(&io, &mut cache, 1_000, settle("r", "dg==")).await;
    send(&io, &mut cache, 50_000, create("later")).await;
    let state = io.stored();
    assert!(!state.promises.contains_key("r.1"));
    assert!(state.receipts.contains_key("r"));
    assert!(!state.receipts.contains_key("r.1"));

    let late = send(&io, &mut cache, 60_000, create_child("r.1", "r")).await;
    assert_eq!(status(&late), 410, "{late}");
    let late = send(&io, &mut cache, 60_000, create_child("r.1.a", "r.1")).await;
    assert_eq!(status(&late), 410, "{late}");
    assert!(!io.stored().promises.contains_key("r.1"));
}

#[tokio::test]
async fn task_fulfill_on_an_evicted_run_conflicts_like_a_settled_run() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    send(&io, &mut cache, 1_000, create("r")).await;
    send(&io, &mut cache, 1_000, settle("r", "dg==")).await;
    let before = send(
        &io,
        &mut cache,
        1_000,
        request("task.fulfill", serde_json::json!({"id": "r", "version": 1, "action": {"kind": "promise.settle", "head": {"corrId": "x", "version": VERSION}, "data": {"id": "r", "state": "resolved", "value": {}}}})),
    )
    .await;
    send(&io, &mut cache, 50_000, create("later")).await;
    assert!(io.stored().receipts.contains_key("r"));
    let after = send(
        &io,
        &mut cache,
        60_000,
        request("task.fulfill", serde_json::json!({"id": "r", "version": 1, "action": {"kind": "promise.settle", "head": {"corrId": "x", "version": VERSION}, "data": {"id": "r", "state": "resolved", "value": {}}}})),
    )
    .await;
    assert_eq!(status(&before), 409);
    assert_eq!(status(&after), 409);
}

fn create_with(id: &str, timeout_at: i64, tags: serde_json::Value) -> RawRequest {
    request(
        "promise.create",
        serde_json::json!({"id": id, "timeoutAt": timeout_at, "param": {}, "tags": tags}),
    )
}

fn task_create(id: &str, tags: serde_json::Value) -> RawRequest {
    request(
        "task.create",
        serde_json::json!({
            "pid": "w", "ttl": 60_000,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "x", "version": VERSION},
                "data": {"id": id, "timeoutAt": FAR, "param": {}, "tags": tags},
            },
        }),
    )
}

async fn settled_run(io: &Io, cache: &mut Cache, now: i64, id: &str, value: &str) {
    send(io, cache, now, create(id)).await;
    let settled = send(io, cache, now, settle(id, value)).await;
    assert_eq!(status(&settled), 200, "{settled}");
}

/// Writes past the window, so everything eligible is evicted.
async fn later_write(io: &Io, cache: &mut Cache) {
    send(io, cache, 50_000, create("later")).await;
}

#[tokio::test]
async fn task_create_does_not_restart_an_evicted_run() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    let target = serde_json::json!({"workflow:target": "nats://workers.main"});
    settled_run(&io, &mut cache, 1_000, "r", "dg==").await;
    settled_run(&io, &mut cache, 1_000, "big", &"eA==".repeat(400)).await;
    later_write(&io, &mut cache).await;

    let again = send(&io, &mut cache, 60_000, task_create("r", target.clone())).await;
    assert_eq!(status(&again), 200, "{again}");
    assert_eq!(again["data"]["task"]["state"], "fulfilled");
    assert_eq!(again["data"]["promise"]["value"]["data"], "dg==");
    let gone = send(&io, &mut cache, 60_000, task_create("big", target)).await;
    assert_eq!(status(&gone), 410, "{gone}");
    let child = serde_json::json!(
        {"workflow:target": "nats://workers.main", "workflow:parent": "r"}
    );
    let child = send(&io, &mut cache, 60_000, task_create("r.1", child)).await;
    assert_eq!(status(&child), 410, "{child}");
    let state = io.stored();
    for id in ["r", "big", "r.1"] {
        assert!(!state.promises.contains_key(id), "{id} recreated");
    }
}

#[tokio::test]
async fn task_fence_does_not_restart_an_evicted_run() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    settled_run(&io, &mut cache, 1_000, "r", "dg==").await;
    later_write(&io, &mut cache).await;
    let target = serde_json::json!({"workflow:target": "nats://workers.main"});
    let held = send(&io, &mut cache, 60_000, task_create("holder", target)).await;
    assert_eq!(status(&held), 200, "{held}");

    let fence = |id: &str, parent: Option<&str>| {
        let mut tags = serde_json::json!({"workflow:target": "nats://workers.main"});
        if let Some(parent) = parent {
            tags["workflow:parent"] = parent.into();
        }
        request(
            "task.fence",
            serde_json::json!({
                "id": "holder", "version": held["data"]["task"]["version"],
                "action": {
                    "kind": "promise.create",
                    "head": {"corrId": "x", "version": VERSION},
                    "data": {"id": id, "timeoutAt": FAR, "param": {}, "tags": tags},
                },
            }),
        )
    };
    let root = send(&io, &mut cache, 60_000, fence("r", None)).await;
    assert_eq!(root["data"]["action"]["head"]["status"], 200, "{root}");
    assert_eq!(
        root["data"]["action"]["data"]["promise"]["state"],
        "resolved"
    );
    let child = send(&io, &mut cache, 60_000, fence("r.1", Some("r"))).await;
    assert_eq!(child["data"]["action"]["head"]["status"], 410, "{child}");
    let state = io.stored();
    assert!(!state.promises.contains_key("r"));
    assert!(!state.promises.contains_key("r.1"));
}

#[tokio::test]
async fn an_empty_target_does_not_bypass_the_evicted_owner() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    settled_run(&io, &mut cache, 1_000, "r", "dg==").await;
    later_write(&io, &mut cache).await;
    let marker = create_with("r/1", FAR, serde_json::json!({"workflow:target": ""}));
    let resp = send(&io, &mut cache, 60_000, marker).await;
    assert_eq!(status(&resp), 410, "{resp}");
    assert!(!io.stored().promises.contains_key("r/1"));
}

#[tokio::test]
async fn a_write_does_not_evict_the_run_it_settles() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    // Created already timed out, so it is settled long before the window.
    let tags = serde_json::json!({"workflow:target": "nats://workers.main"});
    let created = send(&io, &mut cache, 50_000, create_with("expired", 1_000, tags)).await;
    assert_eq!(status(&created), 200, "{created}");
    assert!(io.stored().promises.contains_key("expired"));
}

#[tokio::test]
async fn a_write_does_not_evict_the_run_it_names() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    settled_run(&io, &mut cache, 1_000, "r", "dg==").await;
    let child = send(&io, &mut cache, 50_000, {
        let tags = serde_json::json!(
            {"workflow:target": "nats://workers.main", "workflow:parent": "r"}
        );
        create_with("r.1", 2_000, tags)
    })
    .await;
    assert_eq!(status(&child), 200, "{child}");
    let state = io.stored();
    assert!(state.promises.contains_key("r"));
    assert!(state.promises.contains_key("r.1"));
}

#[tokio::test]
async fn a_family_with_an_independent_descendant_id_is_kept() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    send(&io, &mut cache, 1_000, create("r")).await;
    send(&io, &mut cache, 1_000, create_child("own-id", "r")).await;
    send(&io, &mut cache, 1_000, settle("own-id", "Yw==")).await;
    send(&io, &mut cache, 1_000, settle("r", "dg==")).await;
    later_write(&io, &mut cache).await;
    let state = io.stored();
    assert!(state.promises.contains_key("r"));
    assert!(state.promises.contains_key("own-id"));
}

#[tokio::test]
async fn a_pending_descendant_deeper_than_sixty_four_keeps_the_root() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    send(&io, &mut cache, 1_000, create("r")).await;
    let mut parent = "r".to_owned();
    for i in 1..=70 {
        let id = format!("r.{i}");
        send(&io, &mut cache, 1_000, create_child(&id, &parent)).await;
        parent = id;
    }
    send(&io, &mut cache, 1_000, settle("r", "dg==")).await;
    for i in 1..70 {
        send(&io, &mut cache, 1_000, settle(&format!("r.{i}"), "dg==")).await;
    }
    later_write(&io, &mut cache).await;
    let state = io.stored();
    assert!(state.promises.contains_key("r"));
    assert!(state.receipts.is_empty());
}

#[tokio::test]
async fn external_promises_with_a_target_are_not_runs() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    let external = serde_json::json!(
        {"workflow:target": "nats://workers.main", "workflow:external": "true"}
    );
    send(
        &io,
        &mut cache,
        1_000,
        create_with("external", FAR, external),
    )
    .await;
    send(&io, &mut cache, 1_000, settle("external", "dg==")).await;
    later_write(&io, &mut cache).await;
    let state = io.stored();
    assert!(state.promises.contains_key("external"));
    assert!(state.receipts.is_empty());
}

#[tokio::test]
async fn cas_conflicts_do_not_spend_the_pressure_rounds() {
    install_policy();
    let io = Io::new(8_192);
    let mut cache: Cache = HashMap::new();
    let mut i = 0;
    while serde_json::to_vec(&*io.store.lock().unwrap()).is_ok_and(|b| b.len() < 6_000) {
        settled_run(&io, &mut cache, 1_000, &format!("r{i}"), "dg==").await;
        i += 1;
    }
    // Each pressured save fits and then loses the race.
    io.conflicts.store(5, Ordering::SeqCst);
    let big = request(
        "promise.create",
        serde_json::json!({"id": "big", "timeoutAt": FAR, "param": {"data": "eA==".repeat(700)},
            "tags": {"workflow:target": "nats://workers.main"}}),
    );
    let resp = send(&io, &mut cache, 1_000, big).await;
    assert_eq!(status(&resp), 200, "{resp}");
}

#[tokio::test]
async fn receipt_ttl_runs_from_eviction_and_expires_before_the_next_dispatch() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    let eviction = 100_000_000;
    for id in ["read", "repeat", "task"] {
        settled_run(&io, &mut cache, 1_000, id, "dg==").await;
    }
    send(&io, &mut cache, eviction, create("newer")).await;
    assert!(io.stored().receipts.contains_key("read"));
    let last = eviction + 86_400_000;
    let read = send(&io, &mut cache, last, get("read")).await;
    assert_eq!(status(&read), 200, "{read}");
    let expired = send(&io, &mut cache, last + 1, get("read")).await;
    assert_eq!(status(&expired), 404, "{expired}");
    let restarted = send(&io, &mut cache, last + 1, create("repeat")).await;
    assert_eq!(restarted["data"]["promise"]["state"], "pending");
    let task = send(
        &io,
        &mut cache,
        last + 1,
        task_create(
            "task",
            serde_json::json!({
                "workflow:target": "nats://workers.main"
            }),
        ),
    )
    .await;
    assert_eq!(task["data"]["task"]["state"], "acquired");
    assert!(io.stored().receipts.is_empty());
}

#[tokio::test]
async fn a_bound_inbox_compacts_before_the_run_disappears_and_cannot_rebind() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache = Cache::new();
    send(&io, &mut cache, 1_000, create("run")).await;
    let bind = |generation: u64| {
        request(
            "signal.bind",
            serde_json::json!({
                "inbox": "mail", "generation": generation, "taskId": "run"
            }),
        )
    };
    let bound = send(&io, &mut cache, 1_000, bind(1)).await;
    assert_eq!(status(&bound), 200, "{bound}");
    let message = request(
        "signal.send",
        serde_json::json!({
            "inbox": "mail", "signal": "go", "messageId": "m", "payload": {"data": "YQ=="}
        }),
    );
    let accepted = send(&io, &mut cache, 1_000, message).await;
    assert_eq!(status(&accepted), 200, "{accepted}");
    send(&io, &mut cache, 1_000, settle("run", "dg==")).await;
    assert_eq!(io.stored().inboxes["mail"].messages.len(), 1);
    later_write(&io, &mut cache).await;
    let state = io.stored();
    assert!(state.receipts.contains_key("run"));
    assert_eq!(state.inboxes["mail"].state, "terminal");
    assert!(state.inboxes["mail"].messages.is_empty());
    let fresh = send(&io, &mut cache, 100_000_000, create("run")).await;
    assert_eq!(fresh["data"]["promise"]["state"], "pending");
    let rebound = send(&io, &mut cache, 100_000_000, bind(2)).await;
    assert_eq!(status(&rebound), 409, "{rebound}");
}

#[tokio::test]
async fn unrelated_write_does_not_prune_a_newly_timed_out_child() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache: Cache = HashMap::new();
    send(&io, &mut cache, 1_000, create("root")).await;
    send(
        &io,
        &mut cache,
        1_000,
        create_with(
            "root.1",
            2_000,
            serde_json::json!({
                "workflow:target": "nats://workers.main", "workflow:parent": "root"
            }),
        ),
    )
    .await;
    send(&io, &mut cache, 1_000, settle("root", "dg==")).await;
    later_write(&io, &mut cache).await;
    let result = send(&io, &mut cache, 50_001, get("root.1")).await;
    assert_eq!(
        result["data"]["promise"]["state"], "rejected_timedout",
        "{result}"
    );
}

#[tokio::test]
async fn expired_receipt_does_not_let_an_old_lease_fulfill_a_reused_task_id() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache = Cache::new();
    let start = || {
        task_create(
            "r",
            serde_json::json!({"workflow:target": "nats://workers.main"}),
        )
    };
    let first = send(&io, &mut cache, 1_000, start()).await;
    let old = first["data"]["task"]["version"].as_i64().unwrap();
    // External settlement can race an owner whose requests are still in flight.
    send(&io, &mut cache, 1_001, settle("r", "dg==")).await;
    later_write(&io, &mut cache).await;
    let state = io.stored();
    assert!(state.receipts.contains_key("r"));
    assert!(!state.tasks.contains_key("r"));

    // A different engine can load the origin after the receipt has expired.
    cache.clear();
    io.store.lock().unwrap().get_mut(ORIGIN).unwrap().0 =
        serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    let now = 90_000_000;
    let fresh = send(&io, &mut cache, now, start()).await;
    assert_eq!(fresh["data"]["task"]["state"], "acquired", "{fresh}");
    assert_eq!(fresh["data"]["task"]["attempt"], 1);
    let current = fresh["data"]["task"]["version"].as_i64().unwrap();
    let fulfill = |version: i64| {
        request(
            "task.fulfill",
            serde_json::json!({
                "id": "r", "version": version,
                "action": {
                    "kind": "promise.settle",
                    "head": {"corrId": "x", "version": VERSION},
                    "data": {"id": "r", "state": "resolved", "value": {}},
                },
            }),
        )
    };
    let stale = send(&io, &mut cache, now, fulfill(old)).await;
    assert_eq!(status(&stale), 409, "{stale}");
    assert!(io.stored().promises["r"].is_pending());
    assert_eq!(
        status(&send(&io, &mut cache, now, fulfill(current)).await),
        200
    );
}

#[tokio::test]
async fn expired_receipt_fences_old_offers_and_owners_on_a_recreated_target() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache = Cache::new();
    let tags = serde_json::json!({"workflow:target": "nats://workers.main"});
    let first = send(&io, &mut cache, 1_000, task_create("r", tags)).await;
    let old = first["data"]["task"]["version"].as_i64().unwrap();
    let release = || {
        request(
            "task.release",
            serde_json::json!({"id": "r", "version": old}),
        )
    };
    assert_eq!(status(&send(&io, &mut cache, 1_001, release()).await), 200);
    send(&io, &mut cache, 1_002, settle("r", "dg==")).await;
    later_write(&io, &mut cache).await;
    assert!(io.stored().receipts.contains_key("r"));

    let now = 90_000_000;
    send(&io, &mut cache, now, create("r")).await;
    let offered = io.stored().tasks["r"].version;
    let acquire = |version: i64| {
        request(
            "task.acquire",
            serde_json::json!({"id": "r", "pid": "worker", "ttl": 60_000, "version": version}),
        )
    };
    for version in [0, old] {
        let stale = send(&io, &mut cache, now, acquire(version)).await;
        assert_eq!(status(&stale), 409, "{stale}");
    }
    let acquired = send(&io, &mut cache, now, acquire(offered.into())).await;
    assert_eq!(status(&acquired), 200, "{acquired}");
    let suspend = request(
        "task.suspend",
        serde_json::json!({
            "id": "r", "version": old, "actions": [{
                "kind": "promise.register_callback",
                "head": {"corrId": "x", "version": VERSION},
                "data": {"awaiter": "r", "awaited": "later"},
            }],
        }),
    );
    let fence = request(
        "task.fence",
        serde_json::json!({
            "id": "r", "version": old, "action": {
                "kind": "promise.create",
                "head": {"corrId": "x", "version": VERSION},
                "data": {"id": "late", "timeoutAt": FAR, "param": {}},
            },
        }),
    );
    for req in [release(), suspend, fence] {
        let stale = send(&io, &mut cache, now, req).await;
        assert_eq!(status(&stale), 409, "{stale}");
    }
    let state = io.stored();
    assert!(!state.promises.contains_key("late"));
    assert_eq!(state.tasks["r"].state, "acquired");
}

#[tokio::test]
async fn exhausted_task_versions_do_not_wrap_or_block_other_runs() {
    install_policy();
    let io = Io::new(1_048_576);
    let mut cache = Cache::new();
    send(&io, &mut cache, 1_000, create("r")).await;
    cache.clear();
    {
        let mut store = io.store.lock().unwrap();
        let state = &mut store.get_mut(ORIGIN).unwrap().0;
        state.tasks.get_mut("r").unwrap().version = i32::MAX;
    }
    let acquire = request(
        "task.acquire",
        serde_json::json!({"id": "r", "version": i32::MAX, "pid": "worker", "ttl": 60_000}),
    );
    let tags = serde_json::json!({"workflow:target": "nats://workers.main"});
    for req in [acquire, task_create("r", tags.clone())] {
        let denied = send(&io, &mut cache, 1_001, req).await;
        assert_eq!(status(&denied), 409, "{denied}");
    }
    let state = io.stored();
    assert_eq!(state.tasks["r"].state, "pending");
    assert_eq!(state.tasks["r"].version, i32::MAX);
    send(&io, &mut cache, 1_002, settle("r", "dg==")).await;
    later_write(&io, &mut cache).await;
    assert_eq!(io.stored().tasks["r"].state, "fulfilled");
    let other = send(&io, &mut cache, 50_001, task_create("other", tags)).await;
    assert_eq!(other["data"]["task"]["state"], "acquired", "{other}");
}
