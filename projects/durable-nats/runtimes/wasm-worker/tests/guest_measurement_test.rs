//! Set DURABLE_NATS_WASM_MEASURE=1 and run this ignored test with --nocapture.
//! Compare one factor at a time within each round. Cold means a target cache
//! miss, not a cold OS page cache. Capture::replay always uses a fresh engine.

use std::process::Command;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::PromiseClient;
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::process_task;
use durable_nats_wasm_worker::{
    Batch, Capture, Limits, MemoryCap, ModuleCache, Outcome, WasmWorker, JOURNAL_HEADER,
};
use serde_json::json;
use sha2::{Digest, Sha256};

const SAMPLE: &str = "DURABLE_NATS_WASM_SAMPLE";
const CASES: usize = 8;
const ROUNDS: usize = 4;

fn guest(data_bytes: usize) -> Vec<u8> {
    wat::parse_str(format!(
        r#"(component
          (import "durable:nats/workflow@1.0.0" (instance $workflow
            (export "now" (func (result s64)))))
          (core func $now (canon lower (func $workflow "now")))
          (core module $guest
            (import "workflow" "now" (func $now (result i64)))
            (memory 1)
            (data (i32.const 0) "{}")
            (func (export "run") (param $remaining i64) (result i64)
              (loop $record
                (drop (call $now))
                (local.set $remaining (i64.sub (local.get $remaining) (i64.const 1)))
                (br_if $record (i64.gt_s (local.get $remaining) (i64.const 0))))
              (i64.extend_i32_u (memory.size))))
          (core instance $app (instantiate $guest
            (with "workflow" (instance (export "now" (func $now))))))
          (func (export "run") (param "input" s64) (result s64)
            (canon lift (core func $app "run"))))"#,
        "x".repeat(data_bytes)
    ))
    .unwrap()
}

// Point samples of the entire isolated test process, including the allocator,
// compiled code and SDK state. No claim about peak RSS or attribution.
fn rss_kib() -> Option<u64> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return None;
    }
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn journal(value: &Value) -> (usize, usize) {
    let header = &value.headers.as_ref().unwrap()[JOURNAL_HEADER];
    let batch: Batch = serde_json::from_str(header).unwrap();
    (batch.len(), header.len())
}

async fn sample(case: usize, round: usize, order: usize) {
    let cached = case & 1 != 0;
    let data_bytes = if case & 2 == 0 { 8 } else { 32_768 };
    let events = if case & 4 == 0 { 8 } else { 520 };
    let settings = json!({
        "round": round, "order": order, "cached": cached,
        "data_bytes": data_bytes, "events": events,
        "unix_ms": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis(),
    });
    println!("\n{}", json!({"status":"started", "settings":settings}));
    let binary = guest(data_bytes);
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let cache = ModuleCache::new().unwrap();
    // Both conditions exercise compiler and HTTP client startup before timing.
    let warmup = if cached { binary.clone() } else { guest(1) };
    drop(WasmWorker::with_cache(&warmup, transport.clone(), &cache).unwrap());
    drop(warmup);
    let rss_before = rss_kib();
    let start = Instant::now();
    let worker = WasmWorker::with_cache(&binary, transport.clone(), &cache).unwrap();
    let load_ns = start.elapsed().as_nanos();
    assert_eq!(cache.compilations(), if cached { 1 } else { 2 });

    worker.start("run", "guest", events as i64).await.unwrap();
    let task = transport
        .send("task.get", json!({"id":"run"}))
        .await
        .unwrap();
    let version = i32::try_from(task.data["task"]["version"].as_i64().unwrap()).unwrap();
    let registry = Arc::new(worker.registry("guest"));
    let deps = Arc::new(DependencyMap::new());
    let start = Instant::now();
    process_task(
        registry,
        transport.clone(),
        "run",
        version,
        "worker",
        30_000,
        deps,
    )
    .await
    .unwrap();
    let task_ns = start.elapsed().as_nanos();
    let rss_after_task = rss_kib();

    let promises = PromiseClient::new(transport);
    let root = promises.get("run").await.unwrap();
    assert!(root.is_resolved());
    let pages = codec::decode::<i64>(&root.value).unwrap().unwrap();
    assert_eq!(pages, 1);
    let (mut entries, mut journal_bytes) = journal(&root.value);
    let mut children = Vec::new();
    for index in 0..(events - 1) / Limits::default().batch.get() {
        let child = promises.get(&format!("run/{index}")).await.unwrap();
        let (n, bytes) = journal(&child.param);
        entries += n;
        journal_bytes += bytes;
        children.push(child);
    }
    assert_eq!(entries, events);
    let bytes = serde_json::to_vec(&json!({
        "version": 1, "origin":"test", "revision":1,
        "root":root, "children":children, "references":[]
    }))
    .unwrap();
    let start = Instant::now();
    let capture = Capture::parse(&bytes).unwrap();
    let parse_ns = start.elapsed().as_nanos();
    let start = Instant::now();
    let report = capture.replay(&binary, None).await;
    let replay_ns = start.elapsed().as_nanos();
    let rss_after_replay = rss_kib();
    assert_eq!(report.original.outcome, Outcome::Match);
    assert_eq!(report.engine_changed, Some(false));
    assert_eq!(report.original.unused_values, 0);
    assert_eq!(report.original.denied_writes, 0);
    assert_eq!(report.original.denied_subscriptions, 0);
    println!(
        "{}",
        json!({
            "status":"ok", "settings":settings, "runtime":report.recorded_runtime,
            "component_bytes":binary.len(), "digest":report.recorded_digest,
            "worker_load_ns":load_ns, "sdk_task_ns":task_ns,
            "capture_parse_ns":parse_ns, "offline_replay_ns":replay_ns,
            "guest_linear_bytes":pages as usize * MemoryCap::PAGE_BYTES,
            "rss_before_load_kib":rss_before, "rss_after_task_kib":rss_after_task,
            "rss_after_replay_kib":rss_after_replay,
            "journal_header_bytes":journal_bytes, "flush_children":children.len(),
            "capture_bytes":bytes.len(), "replay_fuel":report.original.fuel_used,
        })
    );
}

#[tokio::test]
#[ignore = "set DURABLE_NATS_WASM_MEASURE=1 for isolated trials, otherwise one smoke case"]
async fn guest_measurement() {
    if std::env::var("DURABLE_NATS_WASM_MEASURE").as_deref() != Ok("1") {
        sample(7, 0, 0).await;
        return;
    }
    if let Ok(index) = std::env::var(SAMPLE) {
        let index = index.parse::<usize>().unwrap();
        assert!(index < CASES * ROUNDS);
        let (round, order) = (index / CASES, index % CASES);
        // Reverse each paired round and rotate the starting condition.
        let case = if round % 2 == 0 {
            order
        } else {
            CASES - 1 - order
        };
        sample((case + round / 2 * 3) % CASES, round, order).await;
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let mut digest = Sha256::new();
    std::io::copy(&mut std::fs::File::open(&exe).unwrap(), &mut digest).unwrap();
    println!(
        "\n{}",
        json!({
            "status":"suite", "binary_sha256":format!("{:x}",digest.finalize()),
            "os":std::env::consts::OS, "arch":std::env::consts::ARCH,
            "debug_assertions":cfg!(debug_assertions), "concurrency":1,
            "rounds":ROUNDS, "cases":CASES, "network":"LocalNetwork",
        })
    );
    for index in 0..CASES * ROUNDS {
        let status = Command::new(&exe)
            .args(["--ignored", "--exact", "guest_measurement", "--nocapture"])
            .env(SAMPLE, index.to_string())
            .status()
            .unwrap();
        assert!(status.success(), "sample {index} failed: {status}");
    }
}
