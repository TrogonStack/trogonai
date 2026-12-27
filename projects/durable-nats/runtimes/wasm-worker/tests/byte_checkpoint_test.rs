mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use common::{LiveServer, Path};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{ChildIdSequencer, DurableEngine, EffectsCache};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::PromiseClient;
use durable_nats_sdk::wire::DurablePromise;
use durable_nats_sdk::worker::{process_task, Registry};
use durable_nats_wasm_worker::{Capture, Outcome, WasmWorker, MAX_CHECKPOINT_BYTES};
use serde_json::json;

const SCHEMA: u32 = 7;
const RUN: &str = "run";

/// Counts one "effect" on each side of the checkpoint. The saved bytes are
/// 0x00ff80 followed by the first effect's result, padded to `size`. A resumed
/// guest checks the length and first bytes, and traps on another schema.
fn guest(save_schema: u32, size: usize) -> Vec<u8> {
    let wat = r#"(component
      (import "durable:nats/workflow@1.0.0" (instance $workflow
        (export "call" (func (param "name" string) (param "arg" s64) (result s64)))))
      (import "durable:nats/byte-checkpoint@1.0.0" (instance $checkpoint
        (type $raw (record (field "schema-version" u32) (field "data" (list u8))))
        (export "state" (type $state (eq $raw)))
        (export "restore" (func (result (option $state))))
        (export "save" (func (param "state" $state)))))
      (core module $heap
        (memory (export "memory") 4)
        (data (i32.const 32) "effect")
        (data (i32.const 1024) "\00\ff\80")
        ;; The host allocates only the restored state.
        (func (export "realloc") (param i32 i32 i32 i32) (result i32) (i32.const 131072)))
      (core instance $mem (instantiate $heap))
      (core func $call (canon lower (func $workflow "call")
        (memory (core memory $mem "memory"))))
      (core func $restore (canon lower (func $checkpoint "restore")
        (memory (core memory $mem "memory"))
        (realloc (core func $mem "realloc"))))
      (core func $save (canon lower (func $checkpoint "save")
        (memory (core memory $mem "memory"))))
      (core module $guest
        (import "heap" "memory" (memory 4))
        (import "w" "call" (func $call (param i32 i32 i64) (result i64)))
        (import "w" "restore" (func $restore (param i32)))
        (import "w" "save" (func $save (param i32 i32 i32)))
        (func $check (param i32) (if (i32.eqz (local.get 0)) (then unreachable)))
        (func (export "run") (param i64) (result i64)
          (local $value i64) (local $ptr i32)
          (call $restore (i32.const 0))
          (if (i32.load8_u (i32.const 0))
            (then
              (call $check (i32.eq (i32.load (i32.const 4)) (i32.const SCHEMA)))
              (call $check (i32.eq (i32.load (i32.const 12)) (i32.const SIZE)))
              (local.set $ptr (i32.load (i32.const 8)))
              (call $check (i32.eq
                (i32.and (i32.load (local.get $ptr)) (i32.const 0xffffff))
                (i32.const 0x80ff00)))
              (local.set $value (i64.load offset=3 align=1 (local.get $ptr))))
            (else
              (local.set $value (call $call (i32.const 32) (i32.const 6) (i64.const 20)))
              (i64.store offset=3 align=1 (i32.const 1024) (local.get $value))
              (call $save (i32.const SAVED) (i32.const 1024) (i32.const SIZE))))
          (call $call (i32.const 32) (i32.const 6) (local.get $value))))
      (core instance $guest (instantiate $guest
        (with "heap" (instance $mem))
        (with "w" (instance
          (export "call" (func $call))
          (export "restore" (func $restore))
          (export "save" (func $save))))))
      (func (export "run") (param "input" s64) (result s64)
        (canon lift (core func $guest "run"))))"#
        .replace("SCHEMA", &SCHEMA.to_string())
        .replace("SAVED", &save_schema.to_string())
        .replace("SIZE", &size.to_string());
    wat::parse_str(wat).unwrap()
}

fn local() -> Arc<Transport> {
    Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"))
}

fn registry(wasm: &[u8], transport: &Arc<Transport>, effects: &Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = WasmWorker::new(wasm, transport.clone())
        .unwrap()
        .checkpoint_registry("wf");
    let effects = effects.clone();
    registry.register("effect", move |_, args| {
        let effects = effects.clone();
        async move {
            effects.fetch_add(1, Ordering::SeqCst);
            codec::encode(&(codec::decode::<i64>(&args[0])?.unwrap() + 1))
        }
    });
    Arc::new(registry)
}

async fn root(transport: &Arc<Transport>) -> DurablePromise {
    PromiseClient::new(transport.clone())
        .get(RUN)
        .await
        .unwrap()
}

fn context(
    transport: &Arc<Transport>,
    registry: Arc<Registry>,
    cache: Arc<EffectsCache>,
) -> Context {
    Context::new(
        RUN,
        0,
        0,
        cache,
        Arc::new(ChildIdSequencer::new()),
        registry,
        transport.clone(),
        Arc::new(DependencyMap::new()),
    )
}

/// Run a guest to its end without settling the root, as a worker lost at that
/// point would leave it.
async fn lose_attempt(wasm: &[u8], transport: &Arc<Transport>, registry: Arc<Registry>) -> i64 {
    let worker = WasmWorker::new(wasm, transport.clone()).unwrap();
    worker.start(RUN, "wf", 0).await.unwrap();
    let context = context(transport, registry, Arc::new(EffectsCache::new()));
    worker.execute(context, vec![]).await.unwrap().output
}

async fn run_task(transport: &Arc<Transport>, registry: Arc<Registry>) -> Result<()> {
    let task = transport
        .send("task.get", json!({"id": RUN}))
        .await
        .unwrap();
    let version = task.data["task"]["version"].as_i64().unwrap() as i32;
    process_task(
        registry,
        transport.clone(),
        RUN,
        version,
        "replacement",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await
}

async fn local_capture(transport: &Arc<Transport>, children: &[&str]) -> Capture {
    let promises = PromiseClient::new(transport.clone());
    let mut stored = Vec::new();
    for id in children {
        stored.push(promises.get(id).await.unwrap());
    }
    let data = json!({
        "version": 1, "origin": "test", "revision": 1,
        "root": root(transport).await, "children": stored, "references": []
    });
    Capture::parse(&serde_json::to_vec(&data).unwrap()).unwrap()
}

async fn assert_replays(capture: &Capture, wasm: &[u8], size: usize) {
    let report = capture.replay(wasm, Some(&guest(SCHEMA + 1, size))).await;
    assert_eq!(report.original.outcome, Outcome::Match, "{report}");
    assert_eq!(report.original.denied_writes, 0);
    let patch = report.patch.unwrap().outcome;
    assert!(
        matches!(&patch, Outcome::Diverged { position, .. } if position == "run/1"),
        "{patch:?}"
    );
}

#[tokio::test]
async fn saved_bytes_resume_a_replacement_and_replay_offline() {
    for size in [11, MAX_CHECKPOINT_BYTES] {
        let wasm = guest(SCHEMA, size);
        let transport = local();
        let effects = Arc::new(AtomicUsize::new(0));
        let first = registry(&wasm, &transport, &effects);
        assert_eq!(lose_attempt(&wasm, &transport, first).await, 22);
        run_task(&transport, registry(&wasm, &transport, &effects))
            .await
            .unwrap();
        let root = root(&transport).await;
        assert!(root.is_resolved(), "{size}: {root:?}");
        assert_eq!(codec::decode::<i64>(&root.value).unwrap(), Some(22));
        assert_eq!(effects.load(Ordering::SeqCst), 2);

        let capture = local_capture(&transport, &["run/0", "run/1", "run/2"]).await;
        assert_replays(&capture, &wasm, size).await;
    }
}

/// Start a run whose only journal entry is a checkpoint holding `stored`.
async fn start_from(
    stored: serde_json::Value,
    wasm: &[u8],
    transport: &Arc<Transport>,
    registry: &Arc<Registry>,
) {
    let worker = WasmWorker::new(wasm, transport.clone()).unwrap();
    worker.start(RUN, "wf", 0).await.unwrap();
    context(transport, registry.clone(), Arc::new(EffectsCache::new()))
        .checkpoint(&stored)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_guest_that_refuses_a_schema_rejects_the_run_without_starting_over() {
    let wasm = guest(SCHEMA, 11);
    let transport = local();
    let effects = Arc::new(AtomicUsize::new(0));
    let registry = registry(&wasm, &transport, &effects);
    let stored = json!({"data": "AP+AFQAAAAAAAAA=", "format": 1, "schema": SCHEMA + 1});
    start_from(stored, &wasm, &transport, &registry).await;
    run_task(&transport, registry).await.unwrap();
    let root = root(&transport).await;
    assert!(root.is_rejected(), "{root:?}");
    assert!(root.value.data.unwrap().contains("guest trapped"));
    assert_eq!(effects.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_refused_schema_with_later_entries_stays_pending() {
    let wasm = guest(SCHEMA + 1, 11);
    let transport = local();
    let effects = Arc::new(AtomicUsize::new(0));
    let registry = registry(&wasm, &transport, &effects);
    lose_attempt(&wasm, &transport, registry.clone()).await;
    run_task(&transport, registry).await.unwrap();
    assert!(root(&transport).await.is_pending());
    assert_eq!(effects.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_unknown_format_leaves_the_run_for_a_compatible_worker() {
    let wasm = guest(SCHEMA, 11);
    let transport = local();
    let effects = Arc::new(AtomicUsize::new(0));
    let registry = registry(&wasm, &transport, &effects);
    let stored = json!({"format": 2, "blob": "elsewhere"});
    start_from(stored, &wasm, &transport, &registry).await;

    let cache = Arc::new(EffectsCache::new());
    DurableEngine::new(transport.clone())
        .load_checkpoint_cache(RUN, &cache)
        .await
        .unwrap();
    let error = WasmWorker::new(&wasm, transport.clone())
        .unwrap()
        .execute(context(&transport, registry.clone(), cache), vec![])
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ClientError::Transient(reason) if reason.contains("checkpoint uses format 2")),
        "{error:?}"
    );

    run_task(&transport, registry).await.unwrap();
    assert!(root(&transport).await.is_pending());
    assert_eq!(effects.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn oversize_state_fails_the_run_without_a_marker() {
    let wasm = guest(SCHEMA, MAX_CHECKPOINT_BYTES + 1);
    let transport = local();
    let effects = Arc::new(AtomicUsize::new(0));
    let registry = registry(&wasm, &transport, &effects);
    let worker = WasmWorker::new(&wasm, transport.clone()).unwrap();
    worker.start(RUN, "wf", 0).await.unwrap();
    run_task(&transport, registry).await.unwrap();
    let root = root(&transport).await;
    assert!(root.is_rejected(), "{root:?}");
    let reason = root.value.data.unwrap();
    assert!(
        reason.contains("checkpoint of 65537 bytes, over the cap of 65536"),
        "{reason}"
    );
    assert_eq!(effects.load(Ordering::SeqCst), 1);
    let promises = PromiseClient::new(transport.clone());
    assert!(promises.get("run/1").await.is_err());

    let report = local_capture(&transport, &["run/0"])
        .await
        .replay(&wasm, None)
        .await;
    assert_eq!(report.original.outcome, Outcome::ReproducedFailure);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn the_largest_state_recovers_on_a_live_engine() {
    let wasm = guest(SCHEMA, MAX_CHECKPOINT_BYTES);
    let server = LiveServer::start().await;
    for path in Path::ALL {
        let origin = format!("byte-checkpoint-{path:?}").to_lowercase();
        let effects = Arc::new(AtomicUsize::new(0));
        let transport = server.transport(path, &origin).await;
        let first = registry(&wasm, &transport, &effects);
        assert_eq!(lose_attempt(&wasm, &transport, first).await, 22);

        let transport = server.transport(path, &origin).await;
        run_task(&transport, registry(&wasm, &transport, &effects))
            .await
            .unwrap();
        let root = root(&transport).await;
        assert!(root.is_resolved(), "{path:?}: {root:?}");
        assert_eq!(codec::decode::<i64>(&root.value).unwrap(), Some(22));
        assert_eq!(effects.load(Ordering::SeqCst), 2);

        let capture = Capture::parse(&server.capture(&origin, RUN).await).unwrap();
        assert_replays(&capture, &wasm, MAX_CHECKPOINT_BYTES).await;
    }
}
