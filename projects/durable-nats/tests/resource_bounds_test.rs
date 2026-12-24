//! Resource retention measurements for finished suspend/resume workloads.
//!
//! The offline tests drive the same pipeline entry points as the other
//! engine tests. The ignored live test uses a real broker and a real engine
//! process. The measured plateau is pinned in
//! `tests/fixtures/resource_bounds/plateau.json`.

mod resource_bounds;

use std::collections::BTreeMap;
use std::path::PathBuf;

use durable_nats::blob_gc::{reclaim, sweep_batch, Reclaim};
use durable_nats::state_blob::{chunk_key, encode_receipt, receipt_key, ReceiptPhase};
use durable_nats::store::Cache;
use resource_bounds::live::{
    measure, rpc, wait_for_blob_gc_control, wait_for_consumers, wait_origin_quiescent,
    BrokerMetrics, EngineProcess, LiveBroker,
};
use resource_bounds::memory_blob::{add_generation, manifest, receipt, Memory as BlobMemory};
use resource_bounds::{
    active_task_counts, cycle_now, run_cycle_offline, run_workload_offline, state_bytes, status_of,
    task_acquire_req, task_create_req, task_fulfill_req, task_suspend_req, MemIo, PLATEAU_CYCLES,
    WORKLOAD_ORIGINS,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

const FIXTURE_PATH: &str = "tests/fixtures/resource_bounds/plateau.json";
const REGENERATE_HINT: &str =
    "If this change is intentional, remeasure and update tests/fixtures/resource_bounds/plateau.json with the MEASURED values printed by this test.";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorkloadFixture {
    origins: usize,
    cycles_per_origin: usize,
    plateau_cycles: usize,
    plateau_double_cycles: usize,
    task_ttl_ms: i64,
    execution_limit_ms: i64,
    promise_timeout_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OfflineFixture {
    state_bytes_per_finished_origin: usize,
    promises_per_finished_origin: usize,
    tasks_per_finished_origin: usize,
    pending_tasks: usize,
    acquired_tasks: usize,
    suspended_tasks: usize,
    acquisition_bookkeeping_entries: usize,
    timers_for_finished_work: usize,
    outbox_messages: usize,
    plateau_state_bytes_at_n: usize,
    plateau_state_bytes_at_2n: usize,
    plateau_state_bytes_per_cycle: usize,
    plateau_promises_per_cycle: usize,
    plateau_tasks_per_cycle: usize,
    state_bytes_tolerance: i64,
    per_cycle_tolerance: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LiveFixture {
    origins: usize,
    cycles_per_origin: usize,
    max_payload_bytes: usize,
    before: BrokerMetrics,
    after: BrokerMetrics,
    stream_count_tolerance: i64,
    byte_tolerance: i64,
    key_count_tolerance: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlateauFixture {
    workload: WorkloadFixture,
    offline: OfflineFixture,
    live: Option<LiveFixture>,
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH)
}

fn load_fixture() -> PlateauFixture {
    let bytes = std::fs::read(fixture_path())
        .unwrap_or_else(|error| panic!("cannot read {FIXTURE_PATH}: {error}. {REGENERATE_HINT}"));
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| panic!("cannot parse {FIXTURE_PATH}: {error}. {REGENERATE_HINT}"))
}

fn assert_within(name: &str, measured: i128, expected: i128, tolerance: i128) {
    let difference = (measured - expected).abs();
    assert!(
        difference <= tolerance,
        "fixture mismatch for {name}: measured {measured}, expected {expected}, tolerance {tolerance}. {REGENERATE_HINT}"
    );
}

fn assert_counts_match_fixture(fixture: &OfflineFixture, state: &durable_nats::store::OriginState) {
    let (pending, acquired, suspended) = active_task_counts(state);
    assert_within(
        "pending tasks",
        pending as i128,
        fixture.pending_tasks as i128,
        0,
    );
    assert_within(
        "acquired tasks",
        acquired as i128,
        fixture.acquired_tasks as i128,
        0,
    );
    assert_within(
        "suspended tasks",
        suspended as i128,
        fixture.suspended_tasks as i128,
        0,
    );
    assert_within(
        "acquisition bookkeeping",
        state.task_acquired_at.len() as i128,
        fixture.acquisition_bookkeeping_entries as i128,
        0,
    );
    assert_within(
        "timers for finished work",
        state.timeouts.len() as i128,
        fixture.timers_for_finished_work as i128,
        0,
    );
    assert_within(
        "outbox messages",
        state.messages.len() as i128,
        fixture.outbox_messages as i128,
        0,
    );
    assert!(state.callbacks.is_empty(), "callbacks must be empty");
    assert!(state.listeners.is_empty(), "listeners must be empty");
    assert_within(
        "promises per finished origin",
        state.promises.len() as i128,
        fixture.promises_per_finished_origin as i128,
        0,
    );
    assert_within(
        "tasks per finished origin",
        state.tasks.len() as i128,
        fixture.tasks_per_finished_origin as i128,
        0,
    );
}

#[tokio::test]
async fn offline_finished_workload_releases_active_bookkeeping() {
    let fixture = load_fixture();
    let io = MemIo::default();
    let mut cache = Cache::new();
    let mut origins = Vec::new();
    for index in 0..WORKLOAD_ORIGINS {
        let origin = format!("resource-bounds-offline-{index}");
        run_workload_offline(&io, &mut cache, &origin, 1)
            .await
            .unwrap();
        origins.push(origin);
    }

    let mut sizes = BTreeMap::new();
    for origin in &origins {
        let state = io.state(origin);
        assert_counts_match_fixture(&fixture.offline, &state);
        let bytes = state_bytes(&state);
        sizes.insert(origin.clone(), bytes);
        eprintln!(
            "MEASURED offline_finished origin={origin} state_bytes={bytes} promises={} tasks={}",
            state.promises.len(),
            state.tasks.len()
        );
    }
    for (origin, bytes) in &sizes {
        assert_within(
            &format!("state bytes for {origin}"),
            *bytes as i128,
            fixture.offline.state_bytes_per_finished_origin as i128,
            fixture.offline.state_bytes_tolerance as i128,
        );
    }
}

// Draining the outbox empties it whether or not finished work cancelled its
// timers, so the outbox count alone cannot show a leaked broker timer. The
// last operation published for each timer subject can.
#[tokio::test]
async fn offline_finished_workload_cancels_every_timer_it_armed() {
    let io = MemIo::default();
    let mut cache = Cache::new();
    let origin = "resource-bounds-timers";
    run_workload_offline(&io, &mut cache, origin, PLATEAU_CYCLES)
        .await
        .unwrap();

    let mut last_op = BTreeMap::new();
    for timeout in io.timeouts.lock().unwrap().iter() {
        last_op.insert(timeout.subject.clone(), timeout.op.clone());
    }
    assert!(
        last_op.values().any(|op| op == "purge"),
        "the workload must arm and cancel timers for this check to mean anything"
    );
    let armed: Vec<&String> = last_op
        .iter()
        .filter(|(_, op)| op.as_str() != "purge")
        .map(|(subject, _)| subject)
        .collect();
    assert!(
        armed.is_empty(),
        "finished work left broker timers armed: {armed:?}"
    );
}

#[tokio::test]
async fn offline_retained_state_plateau_is_measured_and_pinned() {
    let fixture = load_fixture();
    assert_within(
        "workload origins",
        WORKLOAD_ORIGINS as i128,
        fixture.workload.origins as i128,
        0,
    );
    assert_within(
        "workload cycles per origin",
        1,
        fixture.workload.cycles_per_origin as i128,
        0,
    );
    assert_within(
        "workload plateau cycles",
        PLATEAU_CYCLES as i128,
        fixture.workload.plateau_cycles as i128,
        0,
    );
    assert_within(
        "workload plateau double cycles",
        (2 * PLATEAU_CYCLES) as i128,
        fixture.workload.plateau_double_cycles as i128,
        0,
    );
    assert_within(
        "workload task ttl",
        resource_bounds::TASK_TTL_MS as i128,
        fixture.workload.task_ttl_ms as i128,
        0,
    );
    assert_within(
        "workload execution limit",
        resource_bounds::EXECUTION_LIMIT_MS as i128,
        fixture.workload.execution_limit_ms as i128,
        0,
    );
    assert_within(
        "workload promise timeout",
        resource_bounds::PROMISE_TIMEOUT_AT as i128,
        fixture.workload.promise_timeout_at as i128,
        0,
    );

    let io = MemIo::default();
    let mut cache = Cache::new();
    let origin = "resource-bounds-plateau";

    run_workload_offline(&io, &mut cache, origin, PLATEAU_CYCLES)
        .await
        .unwrap();
    let at_n = io.state(origin);
    let bytes_at_n = state_bytes(&at_n);

    for cycle in PLATEAU_CYCLES..(2 * PLATEAU_CYCLES) {
        run_cycle_offline(&io, &mut cache, origin, cycle)
            .await
            .unwrap();
    }
    resource_bounds::quiesce_offline(&io, &mut cache, origin, cycle_now(2 * PLATEAU_CYCLES))
        .await
        .unwrap();
    let at_2n = io.state(origin);
    let bytes_at_2n = state_bytes(&at_2n);

    let (pending, acquired, suspended) = active_task_counts(&at_2n);
    assert_eq!(pending, 0);
    assert_eq!(acquired, 0);
    assert_eq!(suspended, 0);
    assert!(at_2n.task_acquired_at.is_empty());
    assert!(at_2n.timeouts.is_empty());
    assert!(at_2n.messages.is_empty());

    let delta = bytes_at_2n.saturating_sub(bytes_at_n);
    assert_eq!(
        delta % PLATEAU_CYCLES,
        0,
        "state growth must be attributable per cycle"
    );
    let bytes_per_cycle = delta / PLATEAU_CYCLES;
    let promises_per_cycle = (at_2n.promises.len() - at_n.promises.len()) / PLATEAU_CYCLES;
    let tasks_per_cycle = (at_2n.tasks.len() - at_n.tasks.len()) / PLATEAU_CYCLES;

    let measured = json!({
        "workload": {
            "origins": WORKLOAD_ORIGINS,
            "cycles_per_origin": 1,
            "plateau_cycles": PLATEAU_CYCLES,
            "plateau_double_cycles": 2 * PLATEAU_CYCLES,
            "task_ttl_ms": resource_bounds::TASK_TTL_MS,
            "execution_limit_ms": resource_bounds::EXECUTION_LIMIT_MS,
            "promise_timeout_at": resource_bounds::PROMISE_TIMEOUT_AT,
        },
        "offline": {
            "state_bytes_per_finished_origin": fixture.offline.state_bytes_per_finished_origin,
            "promises_per_finished_origin": 2,
            "tasks_per_finished_origin": 2,
            "pending_tasks": 0,
            "acquired_tasks": 0,
            "suspended_tasks": 0,
            "acquisition_bookkeeping_entries": 0,
            "timers_for_finished_work": 0,
            "outbox_messages": 0,
            "plateau_state_bytes_at_n": bytes_at_n,
            "plateau_state_bytes_at_2n": bytes_at_2n,
            "plateau_state_bytes_per_cycle": bytes_per_cycle,
            "plateau_promises_per_cycle": promises_per_cycle,
            "plateau_tasks_per_cycle": tasks_per_cycle,
            "state_bytes_tolerance": fixture.offline.state_bytes_tolerance,
            "per_cycle_tolerance": fixture.offline.per_cycle_tolerance,
        }
    });
    eprintln!("MEASURED plateau {measured}");

    assert_within(
        "plateau state bytes at N",
        bytes_at_n as i128,
        fixture.offline.plateau_state_bytes_at_n as i128,
        fixture.offline.state_bytes_tolerance as i128,
    );
    assert_within(
        "plateau state bytes at 2N",
        bytes_at_2n as i128,
        fixture.offline.plateau_state_bytes_at_2n as i128,
        fixture.offline.state_bytes_tolerance as i128,
    );
    assert_within(
        "plateau state bytes per cycle",
        bytes_per_cycle as i128,
        fixture.offline.plateau_state_bytes_per_cycle as i128,
        fixture.offline.per_cycle_tolerance as i128,
    );
    assert_within(
        "promises per cycle",
        promises_per_cycle as i128,
        fixture.offline.plateau_promises_per_cycle as i128,
        0,
    );
    assert_within(
        "tasks per cycle",
        tasks_per_cycle as i128,
        fixture.offline.plateau_tasks_per_cycle as i128,
        0,
    );
}

#[tokio::test]
async fn collector_keeps_live_and_restored_generations_and_removes_unreferenced() {
    let io = BlobMemory::default();

    let live = receipt("live-origin", 1, 0, ReceiptPhase::Sealed);
    add_generation(&io, &live);
    io.put(&live.root_key, manifest(&live.generation));

    // The restored origin's current root is an earlier snapshot. The newer
    // generation was written after that snapshot and is no longer reachable.
    let restored = receipt("restored-origin", 2, 0, ReceiptPhase::Sealed);
    add_generation(&io, &restored);
    io.put(&restored.root_key, manifest(&restored.generation));
    let superseded = receipt("restored-origin", 3, 0, ReceiptPhase::Sealed);
    add_generation(&io, &superseded);

    let orphan = receipt("orphan-origin", 4, 0, ReceiptPhase::Sealed);
    add_generation(&io, &orphan);

    let result = sweep_batch(&io, "test", 100_000).await.unwrap();
    assert!(result.claimed);
    assert_eq!(result.examined, 4);
    assert_eq!(result.retired, 2);

    for kept in [&live, &restored] {
        assert!(io.present(&receipt_key(&kept.generation)));
        assert!(io.present(&chunk_key(&kept.generation, 0)));
        assert!(io.present(&chunk_key(&kept.generation, 1)));
    }
    for removed in [&superseded, &orphan] {
        assert!(!io.present(&receipt_key(&removed.generation)));
        assert!(!io.present(&chunk_key(&removed.generation, 0)));
        assert!(!io.present(&chunk_key(&removed.generation, 1)));
    }
}

#[tokio::test]
async fn collector_open_receipt_covers_a_chunk_written_during_a_pass() {
    let io = BlobMemory::default();
    let open = receipt("race-origin", 9, 0, ReceiptPhase::Open);
    add_generation(&io, &open);

    // The collector visits chunk 0 before chunk 1. Injecting chunk 0 while
    // chunk 1 is purged exercises the window where a writer adds a chunk
    // after that index was already visited.
    io.inject_on_purge(chunk_key(&open.generation, 0), vec![7]);
    assert_eq!(
        reclaim(&io, &receipt_key(&open.generation), 100_000)
            .await
            .unwrap(),
        Reclaim::Retained
    );
    assert!(io.present(&receipt_key(&open.generation)));
    assert!(
        io.present(&chunk_key(&open.generation, 0)),
        "the late chunk must remain tracked by the open receipt"
    );

    // A later pass with the same open receipt reclaims the late chunk.
    assert_eq!(
        reclaim(&io, &receipt_key(&open.generation), 100_001)
            .await
            .unwrap(),
        Reclaim::Retained
    );
    assert!(!io.present(&chunk_key(&open.generation, 0)));

    let mut sealed = open.clone();
    sealed.phase = ReceiptPhase::Sealed;
    io.put(
        &receipt_key(&sealed.generation),
        encode_receipt(&sealed).unwrap(),
    );
    assert_eq!(
        reclaim(&io, &receipt_key(&sealed.generation), 100_002)
            .await
            .unwrap(),
        Reclaim::Retired
    );
    assert!(!io.present(&receipt_key(&sealed.generation)));
    assert!(!io.present(&chunk_key(&sealed.generation, 0)));
    assert!(!io.present(&chunk_key(&sealed.generation, 1)));
}

async fn run_cycle_live(nc: &async_nats::Client, origin: &str, cycle: usize) -> anyhow::Result<()> {
    let parent = resource_bounds::parent_id(cycle);
    let child = resource_bounds::child_id(cycle);
    let timeout = std::time::Duration::from_secs(10);

    let created_parent = rpc(
        nc,
        &task_create_req(
            origin,
            &parent,
            "parent-worker",
            &format!("p{cycle}-create"),
        ),
        timeout,
    )
    .await?;
    assert_eq!(status_of(&created_parent), 200, "{created_parent}");
    assert_eq!(created_parent["data"]["task"]["state"], "acquired");
    assert_eq!(created_parent["data"]["task"]["version"], 1);

    let created_child = rpc(
        nc,
        &task_create_req(origin, &child, "child-worker", &format!("c{cycle}-create")),
        timeout,
    )
    .await?;
    assert_eq!(status_of(&created_child), 200, "{created_child}");

    let suspended = rpc(
        nc,
        &task_suspend_req(origin, &parent, 1, &child, &format!("p{cycle}-suspend")),
        timeout,
    )
    .await?;
    assert_eq!(status_of(&suspended), 200, "{suspended}");

    let settled_child = rpc(
        nc,
        &task_fulfill_req(
            origin,
            &child,
            1,
            "child-done",
            &format!("c{cycle}-fulfill"),
        ),
        timeout,
    )
    .await?;
    assert_eq!(status_of(&settled_child), 200, "{settled_child}");

    let acquired_parent = rpc(
        nc,
        &task_acquire_req(origin, &parent, 1, &format!("p{cycle}-acquire")),
        timeout,
    )
    .await?;
    assert_eq!(status_of(&acquired_parent), 200, "{acquired_parent}");
    assert_eq!(acquired_parent["data"]["task"]["version"], 2);

    let settled_parent = rpc(
        nc,
        &task_fulfill_req(
            origin,
            &parent,
            2,
            "parent-done",
            &format!("p{cycle}-fulfill"),
        ),
        timeout,
    )
    .await?;
    assert_eq!(status_of(&settled_parent), 200, "{settled_parent}");
    Ok(())
}

fn assert_broker_fixture(
    label: &str,
    measured: &BrokerMetrics,
    expected: &BrokerMetrics,
    fixture: &LiveFixture,
) {
    let count_tolerance = fixture.stream_count_tolerance as i128;
    let byte_tolerance = fixture.byte_tolerance as i128;
    let key_tolerance = fixture.key_count_tolerance as i128;
    assert_within(
        &format!("{label} workflow messages"),
        measured.workflow_messages as i128,
        expected.workflow_messages as i128,
        count_tolerance,
    );
    assert_within(
        &format!("{label} workflow bytes"),
        measured.workflow_bytes as i128,
        expected.workflow_bytes as i128,
        byte_tolerance,
    );
    assert_within(
        &format!("{label} kv messages"),
        measured.kv_messages as i128,
        expected.kv_messages as i128,
        count_tolerance,
    );
    assert_within(
        &format!("{label} kv bytes"),
        measured.kv_bytes as i128,
        expected.kv_bytes as i128,
        byte_tolerance,
    );
    assert_within(
        &format!("{label} kv keys"),
        measured.kv_keys as i128,
        expected.kv_keys as i128,
        key_tolerance,
    );
    assert_within(
        &format!("{label} origin keys"),
        measured.origin_keys as i128,
        expected.origin_keys as i128,
        0,
    );
    assert_within(
        &format!("{label} chunk keys"),
        measured.chunk_keys as i128,
        expected.chunk_keys as i128,
        key_tolerance,
    );
    assert_within(
        &format!("{label} receipt keys"),
        measured.receipt_keys as i128,
        expected.receipt_keys as i128,
        key_tolerance,
    );
    assert_within(
        &format!("{label} reserved keys"),
        measured.reserved_keys as i128,
        expected.reserved_keys as i128,
        key_tolerance,
    );
    assert_within(
        &format!("{label} consumers"),
        measured.consumers as i128,
        expected.consumers as i128,
        0,
    );
    assert_within(
        &format!("{label} consumer pending"),
        measured.consumer_pending as i128,
        expected.consumer_pending as i128,
        0,
    );
    assert_within(
        &format!("{label} consumer ack pending"),
        measured.consumer_ack_pending as i128,
        expected.consumer_ack_pending as i128,
        0,
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn live_broker_and_engine_resource_bounds() -> anyhow::Result<()> {
    let fixture = load_fixture();
    let live_fixture = fixture
        .live
        .as_ref()
        .expect("live fixture section must be present");

    let broker = LiveBroker::start().await?;
    let engine = EngineProcess::start(&broker.nats_url, 1).await?;
    assert_within(
        "live max payload",
        broker.nc.server_info().max_payload as i128,
        live_fixture.max_payload_bytes as i128,
        0,
    );
    wait_for_consumers(&broker.js, 1, std::time::Duration::from_secs(30)).await?;
    wait_for_blob_gc_control(&broker.kv, std::time::Duration::from_secs(10)).await?;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let before = measure(&broker.js, &broker.kv).await?;
    eprintln!("MEASURED live_before {}", serde_json::to_string(&before)?);

    let mut origins = Vec::new();
    for index in 0..live_fixture.origins {
        let origin = format!("resource-bounds-live-{index}");
        for cycle in 0..live_fixture.cycles_per_origin {
            run_cycle_live(&broker.nc, &origin, cycle).await?;
        }
        origins.push(origin);
    }

    let mut states = Vec::new();
    for origin in &origins {
        states.push(
            wait_origin_quiescent(&broker.kv, origin, std::time::Duration::from_secs(15)).await?,
        );
    }
    wait_for_consumers(&broker.js, 1, std::time::Duration::from_secs(30)).await?;
    let after = measure(&broker.js, &broker.kv).await?;

    let measured = json!({
        "origins": live_fixture.origins,
        "cycles_per_origin": live_fixture.cycles_per_origin,
        "max_payload_bytes": live_fixture.max_payload_bytes,
        "before": before,
        "after": after,
        "stream_count_tolerance": live_fixture.stream_count_tolerance,
        "byte_tolerance": live_fixture.byte_tolerance,
        "key_count_tolerance": live_fixture.key_count_tolerance,
    });
    eprintln!("MEASURED live {}", serde_json::to_string(&measured)?);

    for state in &states {
        let (pending, acquired, suspended) = active_task_counts(state);
        assert_eq!(pending, 0);
        assert_eq!(acquired, 0);
        assert_eq!(suspended, 0);
        assert!(state.task_acquired_at.is_empty());
        assert!(state.timeouts.is_empty());
        assert!(state.messages.is_empty());
    }

    assert_eq!(
        after.consumers, before.consumers,
        "consumer count must return to its starting value"
    );
    assert_eq!(
        after.consumer_pending, before.consumer_pending,
        "consumer pending count must return to its starting value"
    );
    assert_eq!(
        after.consumer_ack_pending, before.consumer_ack_pending,
        "consumer ack-pending count must return to its starting value"
    );
    assert_eq!(after.consumer_pending, 0);
    assert_eq!(after.consumer_ack_pending, 0);
    assert_eq!(after.origin_keys, live_fixture.origins);

    assert_broker_fixture("before", &before, &live_fixture.before, live_fixture);
    assert_broker_fixture("after", &after, &live_fixture.after, live_fixture);

    engine.stop().await;
    Ok(())
}
