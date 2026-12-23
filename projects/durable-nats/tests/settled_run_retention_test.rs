//! Settled-run retention through the shared pipeline: thousands of short runs
//! on one origin must not exhaust the origin state budget, and a repeated
//! request for an evicted run still answers with the original outcome.

use std::collections::HashMap;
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
}

impl Io {
    fn new(max_payload: usize) -> Self {
        Io {
            store: Mutex::new(HashMap::new()),
            limit: PayloadLimit::from_max_payload(max_payload),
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
        if current != revision {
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
        receipt_ttl_ms: 0,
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
