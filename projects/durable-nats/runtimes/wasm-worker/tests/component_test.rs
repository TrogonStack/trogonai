use std::sync::Arc;

use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::PromiseClient;
use durable_nats_sdk::wire::DurablePromise;
use durable_nats_sdk::worker::process_task;
use durable_nats_wasm_worker::{
    Batch, BatchEntry, Capture, EngineFailure, Fuel, HostInterface, Limits, ModuleHash, Outcome,
    WasmWorker, JOURNAL_HEADER, MODULE_TAG,
};
use serde_json::json;

const INPUT: i64 = -42;
const GUEST: &str = r#"(component
  (import "durable:nats/workflow@1.0.0" (instance $workflow
    (export "now" (func (result s64)))
    (export "random" (func (result f64)))
    (export "sleep" (func (param "millis" s64)))))
  (core func $now (canon lower (func $workflow "now")))
  (core func $random (canon lower (func $workflow "random")))
  (core func $sleep (canon lower (func $workflow "sleep")))
  (core module $guest
    (import "workflow" "now" (func $now (result i64)))
    (import "workflow" "random" (func $random (result f64)))
    (import "workflow" "sleep" (func $sleep (param i64)))
    (func (export "run") (param $input i64) (result i64)
      BODY))
  (core instance $guest (instantiate $guest
    (with "workflow" (instance
      (export "now" (func $now))
      (export "random" (func $random))
      (export "sleep" (func $sleep))))))
  (func (export "run") (param "input" s64) (result s64)
    (canon lift (core func $guest "run"))))"#;

fn component(body: &str) -> Vec<u8> {
    wat::parse_str(GUEST.replace("BODY", body)).unwrap()
}

async fn run(bytes: &[u8], limits: Limits) -> (DurablePromise, PromiseClient) {
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let worker = WasmWorker::new(bytes, transport.clone())
        .unwrap()
        .limits(limits);
    worker.start("run", "guest", INPUT).await.unwrap();
    let task = transport
        .send("task.get", json!({"id":"run"}))
        .await
        .unwrap();
    let version = task.data["task"]["version"].as_i64().unwrap() as i32;
    process_task(
        Arc::new(worker.registry("guest")),
        transport.clone(),
        "run",
        version,
        "worker",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .unwrap();
    let promises = PromiseClient::new(transport);
    (promises.get("run").await.unwrap(), promises)
}

fn snapshot(root: &DurablePromise, children: &[DurablePromise]) -> Vec<u8> {
    let snapshot = json!({
        "version": 1, "origin": "test", "revision": 1,
        "root": root, "children": children, "references": []
    });
    serde_json::to_vec(&snapshot).unwrap()
}

fn capture(root: &DurablePromise, children: &[DurablePromise]) -> Capture {
    Capture::parse(&snapshot(root, children)).unwrap()
}

#[tokio::test]
async fn component_replay_uses_the_pinned_binary_and_exact_recorded_values() {
    let binary = component(
        "(i64.xor (local.get $input)
               (i64.xor (call $now) (i64.reinterpret_f64 (call $random))))",
    );
    let (root, _) = run(&binary, Limits::default()).await;
    assert!(root.is_resolved(), "{root:?}");
    assert_eq!(root.tags[MODULE_TAG], ModuleHash::of(&binary).as_str());
    let headers = root.value.headers.as_ref().unwrap();
    let tail: Batch = serde_json::from_str(&headers[JOURNAL_HEADER]).unwrap();
    let [BatchEntry::Now(now), BatchEntry::Random(random)] = tail.entries() else {
        panic!("unexpected journal {tail:?}");
    };
    let expected = INPUT ^ now.as_i64() ^ random.as_f64().to_bits() as i64;
    assert_eq!(codec::decode::<i64>(&root.value).unwrap(), Some(expected));

    let recorded = capture(&root, &[]);
    let reordered = component("(drop (call $random)) (call $now)");
    let report = recorded.replay(&binary, Some(&reordered)).await;
    assert_eq!(report.original.outcome, Outcome::Match);
    let runtime = report.recorded_runtime.as_ref().unwrap();
    assert_eq!(runtime.wasmtime, wasmtime_environ::VERSION);
    assert_eq!(runtime.host, HostInterface::Component);
    assert_eq!(report.original.runtime.as_ref(), Some(runtime));
    assert_eq!(report.engine_changed, Some(false));
    assert!(report.original.fuel_used.unwrap() > 0);
    assert_eq!(report.original.unused_values, 0);
    assert_eq!(report.original.denied_writes, 0);
    assert!(
        matches!(report.patch.unwrap().outcome, Outcome::Diverged { position, .. }
        if position == "run#journal/0")
    );
    assert_eq!(
        recorded.replay(&reordered, None).await.original.outcome,
        Outcome::DigestMismatch
    );
}

#[tokio::test]
async fn component_timer_suspends_and_replay_checks_the_duration() {
    let timer = component("(call $sleep (i64.const 3600000)) (local.get $input)");
    let (root, promises) = run(&timer, Limits::default()).await;
    assert!(root.is_pending(), "{root:?}");
    let child = promises.get("run/0").await.unwrap();
    assert!(child.is_pending());
    let changed = component("(call $sleep (i64.const 1)) (local.get $input)");
    let report = capture(&root, &[child])
        .replay(&timer, Some(&changed))
        .await;
    assert_eq!(
        report.original.outcome,
        Outcome::Frontier {
            position: "run/0".into()
        }
    );
    assert_eq!(
        report.patch.unwrap().outcome,
        Outcome::Diverged {
            position: "run/0".into(),
            expected: "sleep(3600000)".into(),
            observed: "sleep(1)".into(),
        }
    );
}

#[tokio::test]
async fn component_rejects_a_wrong_wit_type_even_when_both_lower_to_i64() {
    let wrong = GUEST.replacen("(result s64)", "(result u64)", 1);
    let binary = wat::parse_str(wrong.replace("BODY", "(call $now)")).unwrap();
    let (root, _) = run(&binary, Limits::default()).await;
    assert!(root.is_rejected(), "{root:?}");
    assert!(root.value.data.unwrap().contains("cannot be instantiated"));
}

#[tokio::test]
async fn component_execution_enforces_the_worker_fuel_limit() {
    let binary = component("(loop $spin (br $spin)) (local.get $input)");
    let limits = Limits {
        fuel: Fuel::new(10_000),
        ..Limits::default()
    };
    let (root, _) = run(&binary, limits).await;
    assert!(root.is_rejected(), "{root:?}");
    assert!(root.value.data.unwrap().contains("fuel budget of 10000"));
}

#[tokio::test]
async fn diagnostics_are_available_only_to_an_offline_patch() {
    let debug = wat::parse_str(
        r#"(component
      (import "durable:nats/diagnostics@1.0.0" (instance $diagnostics
        (export "debug" (func (param "text" string)))))
      (core module $heap
        (memory (export "memory") 1)
        (data (i32.const 0) "ready"))
      (core instance $mem (instantiate $heap))
      (core func $debug (canon lower (func $diagnostics "debug") (memory (core memory $mem "memory"))))
      (core module $guest
        (import "d" "debug" (func $debug (param i32 i32)))
        (func (export "run") (param i64) (result i64)
          (call $debug (i32.const 0) (i32.const 5)) local.get 0))
      (core instance $guest (instantiate $guest
        (with "d" (instance (export "debug" (func $debug))))))
      (func (export "run") (param "input" s64) (result s64)
        (canon lift (core func $guest "run"))))"#,
    )
    .unwrap();
    let (denied, _) = run(&debug, Limits::default()).await;
    assert!(denied.is_rejected());
    assert!(denied
        .value
        .data
        .unwrap()
        .contains("cannot be instantiated"));
    let original = component("(local.get $input)");
    let (root, _) = run(&original, Limits::default()).await;
    let report = capture(&root, &[]).replay(&original, Some(&debug)).await;
    let patch = report.patch.unwrap();
    assert_eq!(patch.outcome, Outcome::Match);
    assert_eq!(patch.debug, "ready");
}

#[tokio::test]
async fn component_memory_uses_the_worker_limit() {
    let binary = wat::parse_str(GUEST.replace("BODY", "(local.get $input)").replace(
        "(func (export \"run\") (param $input",
        "(memory 2) (func (export \"run\") (param $input",
    ))
    .unwrap();
    let limits = Limits {
        memory: durable_nats_wasm_worker::MemoryCap::pages(1),
        ..Limits::default()
    };
    let (root, _) = run(&binary, limits).await;
    assert!(root.is_rejected());
    assert!(root.value.data.as_ref().unwrap().contains("memory cap"));
    compare::compare(&snapshot(&root, &[]), &binary).await;
    let report = capture(&root, &[]).replay(&binary, None).await;
    assert_eq!(report.original.outcome, Outcome::ReproducedFailure);
    assert_eq!(
        report.original.engine_failure,
        Some(EngineFailure::MemoryLimit)
    );
}

#[tokio::test]
async fn replay_reproduces_a_rejection_under_the_recorded_fuel_budget() {
    // The same finite computation completes under the debugger defaults.
    let binary = component(
        "(loop $count
        (local.set $input (i64.add (local.get $input) (i64.const 1)))
        (br_if $count (i64.ne (local.get $input) (i64.const 0))))
        (local.get $input)",
    );
    let limits = Limits {
        fuel: Fuel::new(32),
        ..Limits::default()
    };
    let (root, _) = run(&binary, limits).await;
    assert!(root.is_rejected());
    assert!(root
        .value
        .data
        .as_deref()
        .unwrap()
        .contains("fuel budget of 32"));
    let report = capture(&root, &[]).replay(&binary, Some(&binary)).await;
    assert_eq!(report.original.outcome, Outcome::ReproducedFailure);
    assert_eq!(
        report.original.engine_failure,
        Some(EngineFailure::FuelExhausted)
    );
    let patch = report.patch.unwrap();
    assert_eq!(patch.outcome, Outcome::ReproducedFailure);
    assert_eq!(patch.engine_failure, Some(EngineFailure::FuelExhausted));
    assert_eq!(patch.runtime.unwrap().fuel, 32);
}

#[path = "common/compare.rs"]
mod compare;

#[tokio::test]
async fn replay_on_both_sides_of_the_first_successful_fuel_budget() {
    let binary = component(
        "(loop $count
        (local.set $input (i64.add (local.get $input) (i64.const 1)))
        (br_if $count (i64.ne (local.get $input) (i64.const 0))))
        (local.get $input)",
    );
    let limits = |fuel| Limits {
        fuel: Fuel::new(fuel),
        ..Limits::default()
    };
    let (mut low, mut high) = (1, 4096);
    while high - low > 1 {
        let mid = (low + high) / 2;
        if run(&binary, limits(mid)).await.0.is_resolved() {
            high = mid;
        } else {
            low = mid;
        }
    }
    for budget in [low, high] {
        let (root, _) = run(&binary, limits(budget)).await;
        let report = capture(&root, &[]).replay(&binary, None).await.original;
        if budget == low {
            assert!(root.is_rejected());
            assert_eq!(report.outcome, Outcome::ReproducedFailure);
            assert_eq!(report.engine_failure, Some(EngineFailure::FuelExhausted));
        } else {
            assert!(root.is_resolved());
            assert_eq!(report.outcome, Outcome::Match);
            assert!(report.fuel_used.unwrap() <= high);
        }
        compare::compare(&snapshot(&root, &[]), &binary).await;
    }
}
