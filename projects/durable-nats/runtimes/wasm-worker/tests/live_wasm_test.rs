mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{LiveServer, Path};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{
    ChildIdSequencer, ChildIdentity, DurableEngine, EffectsCache, ParamHeaders, ARGS_TAG,
};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::PromiseClient;
use durable_nats_sdk::recorded::{NOW_FUNCTION, RANDOM_FUNCTION};
use durable_nats_sdk::wire::{DurablePromise, Value};
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig};
use durable_nats_wasm_worker::{
    Batch, BatchCap, BatchEntry, ByteLimit, Capture, CaptureError, Fuel, HttpPolicy, Limits,
    MemoryCap, Outcome, WasmWorker, JOURNAL_HEADER, MODULE_TAG,
};

const BATCHED: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "random" (func $random (result f64)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (local $t i64) (local $r f64) (local $d i64)
    (local.set $t (call $now))
    (local.set $r (call $random))
    (local.set $d (call $call (i32.const 0) (i32.const 6) (local.get $input)))
    (i64.add (i64.add (local.get $t) (local.get $d))
             (i64.trunc_f64_s (f64.mul (local.get $r) (f64.const 1000))))))
"#;

const SLEEPER: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "random" (func $random (result f64)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (import "durable" "sleep" (func $sleep (param i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (local $t i64) (local $r f64) (local $d i64)
    (local.set $t (call $now))
    (local.set $r (call $random))
    (call $sleep (i64.const 1500))
    (local.set $d (call $call (i32.const 0) (i32.const 6) (local.get $input)))
    (i64.add (i64.add (local.get $t) (local.get $d))
             (i64.trunc_f64_s (f64.mul (local.get $r) (f64.const 1000))))))
"#;

const TAILER: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "random" (func $random (result f64)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (local $d i64)
    (local.set $d (call $call (i32.const 0) (i32.const 6) (local.get $input)))
    (drop (call $random))
    (i64.add (local.get $d) (call $now))))
"#;

const RANDOM_FIRST: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "random" (func $random (result f64)))
  (func (export "run") (param $input i64) (result i64)
    (drop (call $random))
    (call $now)))
"#;

fn guest(wat: &str, transport: &Arc<Transport>) -> WasmWorker {
    let wasm = wat::parse_str(wat).expect("valid wat");
    WasmWorker::new(&wasm, transport.clone()).expect("compile")
}

fn register_guest(registry: &mut Registry, name: &str, worker: &WasmWorker) {
    let worker = worker.clone();
    registry.register(name, move |ctx, args| {
        let worker = worker.clone();
        async move {
            let execution = worker.execute(ctx, args).await?;
            let value = codec::encode(&execution.output)?;
            Ok(execution.tail.headers()?.apply(value))
        }
    });
}

fn int(value: &Value) -> i64 {
    codec::decode::<i64>(value).unwrap().unwrap()
}

fn batch_of(promise: &DurablePromise) -> Batch {
    Batch::of_promise(promise).unwrap()
}

fn tail_of(promise: &DurablePromise) -> Batch {
    let raw = promise
        .value
        .headers
        .as_ref()
        .and_then(|h| h.get(JOURNAL_HEADER))
        .expect("tail header")
        .clone();
    Batch::of_headers(&ParamHeaders::new().with(JOURNAL_HEADER, raw), &promise.id).unwrap()
}

async fn settled(promises: &PromiseClient, id: &str) -> DurablePromise {
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if let Ok(promise) = promises.get(id).await {
            if promise.is_settled() {
                return promise;
            }
        }
        assert!(Instant::now() < deadline, "{id} did not settle in 180s");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn context(transport: &Arc<Transport>, run_id: &str) -> Context {
    let cache = Arc::new(EffectsCache::new());
    DurableEngine::new(transport.clone())
        .load_cache(run_id, &cache)
        .await
        .expect("load journal");
    Context::new(
        run_id,
        0,
        0,
        cache,
        Arc::new(ChildIdSequencer::new()),
        Arc::new(Registry::new()),
        transport.clone(),
        Arc::new(DependencyMap::new()),
    )
}

fn now_and_random(batch: &Batch) -> (i64, f64) {
    let BatchEntry::Now(now) = batch.entries()[0] else {
        panic!("first entry is not now: {batch:?}");
    };
    let BatchEntry::Random(random) = batch.entries()[1] else {
        panic!("second entry is not random: {batch:?}");
    };
    (now.as_i64(), random.as_f64())
}

async fn run_all_scenarios(path: Path) {
    let server = LiveServer::start().await;
    let origin = match path {
        Path::Nats => "wasm-live-nats",
        Path::Connect => "wasm-live-connect",
    };
    let transport = server.transport(path, origin).await;
    let promises = PromiseClient::new(transport.clone());

    let batched = guest(BATCHED, &transport);
    let sleeper = guest(SLEEPER, &transport);
    let tailer = guest(TAILER, &transport)
        .limits(Limits {
            fuel: Fuel::new(1_000_000),
            memory: MemoryCap::pages(2),
            batch: BatchCap::new(3).unwrap(),
        })
        .http_policy(HttpPolicy::default().request_cap(ByteLimit::new(1024)));

    let mut registry = Registry::new();
    batched.register_effects(&mut registry);
    registry.register("double", |_, args| async move {
        let n = codec::decode::<i64>(&args[0]).unwrap().unwrap();
        codec::encode(&(n * 2))
    });
    register_guest(&mut registry, "batched", &batched);
    register_guest(&mut registry, "sleeper", &sleeper);
    register_guest(&mut registry, "tailer", &tailer);

    let config = WorkerConfig {
        nats_url: server.nats_url.clone(),
        group: "wasm".to_owned(),
        pid: "wasm-live-pid".to_owned(),
        ttl: 30_000,
        ..WorkerConfig::default()
    };
    let (delivery, cid) =
        common::subscriptions::delivery(&server.nats_url, transport.origin()).await;
    let worker = Worker::new(
        config,
        registry,
        transport.clone(),
        Arc::new(DependencyMap::new()),
    )
    .with_delivery_network(delivery);
    let mut worker_loop = tokio::spawn(async move { worker.start().await });
    server
        .wait_for_worker_tasks("wasm", [("wasm-live-pid", cid, &mut worker_loop)])
        .await;

    batched_values_are_stored_on_the_call_child(&promises, &batched).await;
    a_live_worker_cannot_replace_the_pinned_module(&transport, &promises).await;
    a_sleep_suspends_and_resumes_from_the_stored_batch(&promises, &sleeper).await;
    completion_carries_the_tail(&promises, &tailer).await;

    worker_loop.abort();
    let _ = worker_loop.await;
    let batch = server.capture(origin, "live-batched").await;
    let tail = server.capture(origin, "live-tailer").await;
    let sleeper = server.capture(origin, "live-sleeper").await;
    drop(server);

    compare_against_the_recorded_batch(&batch).await;
    for (capture, guest) in [(tail, TAILER), (sleeper, SLEEPER)] {
        let original = wat::parse_str(guest).unwrap();
        let report = Capture::parse(&capture)
            .unwrap()
            .replay(&original, None)
            .await;
        assert_eq!(report.original.outcome, Outcome::Match);
        assert!(report.recorded_runtime.is_some());
        assert_eq!(report.recorded_runtime, report.original.runtime);
        if guest == TAILER {
            let runtime = report.original.runtime.unwrap();
            assert_eq!(runtime.fuel, 1_000_000);
            assert!((1..=runtime.fuel).contains(&report.original.fuel_used.unwrap()));
            assert_eq!(runtime.memory_bytes, 131_072);
            assert_eq!(runtime.batch_entries, 3);
            assert_eq!(runtime.request_bytes, 1024);
        }
    }
}

async fn batched_values_are_stored_on_the_call_child(
    promises: &PromiseClient,
    worker: &WasmWorker,
) {
    worker.start("live-batched", "batched", 21).await.unwrap();
    let root = settled(promises, "live-batched").await;
    assert!(root.is_resolved(), "root: {root:?}");

    let call = promises.get("live-batched/0").await.unwrap();
    assert_eq!(
        ChildIdentity::of(&call),
        ChildIdentity::Function("double".into())
    );
    assert!(call.is_resolved());
    assert_eq!(int(&call.value), 42);
    assert!(promises.get("live-batched/1").await.is_err());

    let batch = batch_of(&call);
    assert_eq!(batch.len(), 2);
    let (now, random) = now_and_random(&batch);
    assert_eq!(int(&root.value), now + 42 + (random * 1000.0) as i64);
}

async fn a_live_worker_cannot_replace_the_pinned_module(
    transport: &Arc<Transport>,
    promises: &PromiseClient,
) {
    let before = promises.get("live-batched/0").await.unwrap();
    let pin = promises.get("live-batched").await.unwrap().tags[MODULE_TAG].clone();
    let error = guest(RANDOM_FIRST, transport)
        .execute(context(transport, "live-batched").await, vec![])
        .await
        .unwrap_err();
    assert!(matches!(error, ClientError::Transient(_)), "{error:?}");
    assert!(error.to_string().contains(&pin));
    assert_eq!(
        promises.get("live-batched").await.unwrap().tags[MODULE_TAG],
        pin
    );
    assert_eq!(
        promises.get("live-batched/0").await.unwrap().param.headers,
        before.param.headers
    );
}

async fn compare_against_the_recorded_batch(bytes: &[u8]) {
    let capture = Capture::parse(bytes).unwrap();
    let original = wat::parse_str(BATCHED).unwrap();
    let reordered = wat::parse_str(RANDOM_FIRST).unwrap();
    let report = capture.replay(&original, Some(&reordered)).await;
    assert_eq!(report.original.outcome, Outcome::Match);
    assert_eq!(
        report.patch.unwrap().outcome,
        Outcome::Diverged {
            position: "live-batched/0#journal/0".into(),
            expected: NOW_FUNCTION.into(),
            observed: RANDOM_FUNCTION.into(),
        }
    );

    let changed = wat::parse_str(BATCHED.replace(
        "(i64.add (local.get $t) (local.get $d))",
        "(i64.sub (local.get $t) (local.get $d))",
    ))
    .unwrap();
    let report = capture.replay(&original, Some(&changed)).await;
    assert_eq!(report.original.outcome, Outcome::Match);
    assert_eq!(report.patch.unwrap().outcome, Outcome::ResultMismatch);

    let diagnostic = BATCHED
        .replace(
            "(module",
            r#"(module (import "durable" "debug" (func $debug (param i32 i32)))"#,
        )
        .replace(
            "(local.set $d",
            "(call $debug (i32.const 0) (i32.const 6)) (local.set $d",
        );
    let patch = wat::parse_str(diagnostic).unwrap();
    let report = capture.replay(&original, Some(&patch)).await;
    assert_eq!(report.original.outcome, Outcome::Match);
    assert!(report.original.debug.is_empty());
    let patch = report.patch.unwrap();
    assert_eq!(patch.outcome, Outcome::Match);
    assert!(patch.debug.contains("double"));

    let mut truncated: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    for (pointer, tag) in [("/root/tags", MODULE_TAG), ("/children/0/tags", ARGS_TAG)] {
        let mut missing_digest = truncated.clone();
        missing_digest
            .pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(tag)
            .unwrap();
        assert!(matches!(
            Capture::parse(&serde_json::to_vec(&missing_digest).unwrap()),
            Err(CaptureError::InsufficientHistory)
        ));
    }
    truncated["children"].as_array_mut().unwrap().clear();
    let truncated = Capture::parse(&serde_json::to_vec(&truncated).unwrap()).unwrap();
    let report = truncated.replay(&original, Some(&reordered)).await;
    assert_eq!(report.original.outcome, Outcome::InsufficientHistory);
    assert!(report.patch.is_none());
    assert!(matches!(
        Capture::parse(&bytes[..bytes.len() / 2]),
        Err(CaptureError::Corrupt)
    ));
}

async fn a_sleep_suspends_and_resumes_from_the_stored_batch(
    promises: &PromiseClient,
    worker: &WasmWorker,
) {
    let started = Instant::now();
    worker.start("live-sleeper", "sleeper", 10).await.unwrap();
    let root = settled(promises, "live-sleeper").await;
    assert!(root.is_resolved(), "root: {root:?}");
    assert!(
        started.elapsed() >= Duration::from_millis(1400),
        "resumed after {:?}",
        started.elapsed()
    );

    let timer = promises.get("live-sleeper/0").await.unwrap();
    assert_eq!(ChildIdentity::of(&timer), ChildIdentity::Timer);
    assert!(timer.is_resolved());
    let batch = batch_of(&timer);
    assert_eq!(batch.len(), 2);
    let (now, random) = now_and_random(&batch);

    let call = promises.get("live-sleeper/1").await.unwrap();
    assert_eq!(int(&call.value), 20);
    assert!(batch_of(&call).is_empty());

    assert_eq!(int(&root.value), now + 20 + (random * 1000.0) as i64);
}

async fn completion_carries_the_tail(promises: &PromiseClient, worker: &WasmWorker) {
    worker.start("live-tailer", "tailer", 4).await.unwrap();
    let root = settled(promises, "live-tailer").await;
    assert!(root.is_resolved(), "root: {root:?}");

    let call = promises.get("live-tailer/0").await.unwrap();
    assert!(batch_of(&call).is_empty());
    assert!(promises.get("live-tailer/1").await.is_err());

    let tail = tail_of(&root);
    assert_eq!(tail.len(), 2);
    let BatchEntry::Now(now) = tail.entries()[1] else {
        panic!("tail: {tail:?}");
    };
    assert_eq!(int(&root.value), 8 + now.as_i64());
    assert!(root
        .value
        .headers
        .as_ref()
        .unwrap()
        .contains_key(JOURNAL_HEADER));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn batching_over_nats_against_the_real_server() {
    run_all_scenarios(Path::Nats).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn batching_over_connect_rpc_against_the_real_server() {
    run_all_scenarios(Path::Connect).await;
}
