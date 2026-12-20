//! Compare recovery after losing the root result of a 200-call component.
#[path = "../tests/common/mod.rs"]
mod common;

use common::{LiveServer, Path};
use durable_nats_sdk::{
    codec,
    context::{Context, DependencyMap},
    durable::{ChildIdSequencer, EffectsCache},
    network::Transport,
    promises::PromiseClient,
    worker::process_task,
};
use durable_nats_wasm_worker::WasmWorker;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Instant, SystemTime},
};

async fn sample(
    transport: Arc<Transport>,
    path: Path,
    round: usize,
    interval: i64,
    pair: Option<(&str, &tokio::sync::Barrier)>,
) {
    let id = "checkpoint-counter";
    let wasm = wat::parse_str(include_str!("checkpoint.wat")).unwrap();
    let worker = WasmWorker::new(&wasm, transport.clone()).unwrap();
    let mut registry = if interval == 0 {
        worker.registry("counter")
    } else {
        worker.checkpoint_registry("counter")
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    registry.register("advance", move |_, args| {
        let counter = counter.clone();
        async move {
            let n = codec::decode::<i64>(&args[0])?.unwrap();
            assert_eq!(counter.fetch_add(1, Ordering::SeqCst), n as usize);
            codec::encode(&(n + 1))
        }
    });
    let registry = Arc::new(registry);
    worker.start(id, "counter", interval).await.unwrap();
    let ctx = Context::new(
        id,
        0,
        0,
        Arc::new(EffectsCache::new()),
        Arc::new(ChildIdSequencer::new()),
        registry.clone(),
        transport.clone(),
        Arc::new(DependencyMap::new()),
    );
    let at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let begin = Instant::now();
    let execution = worker
        .execute(ctx, vec![codec::encode(&interval).unwrap()])
        .await
        .unwrap();
    let write_us = begin.elapsed().as_micros();
    assert_eq!(execution.output, 200);
    assert_eq!(calls.load(Ordering::SeqCst), 200);
    // Lose this attempt before root settlement. Resume using the live task
    // handler, including acquisition, journal loading and root settlement.
    drop(execution);
    let task = transport
        .send("task.get", serde_json::json!({"id":id}))
        .await
        .unwrap();
    let version = task.data["task"]["version"].as_i64().unwrap() as i32;
    if let Some((_, barrier)) = pair {
        barrier.wait().await;
    }
    let resume = Instant::now();
    process_task(
        registry,
        transport.clone(),
        id,
        version,
        "benchmark",
        120_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .unwrap();
    let resume_us = resume.elapsed().as_micros();
    let root = PromiseClient::new(transport).get(id).await.unwrap();
    assert!(root.is_resolved(), "root state {}", root.state);
    assert_eq!(codec::decode::<i64>(&root.value).unwrap(), Some(200));
    assert_eq!(calls.load(Ordering::SeqCst), 200);
    let mut result = serde_json::json!({"transport":format!("{path:?}"),"round":round,"interval":interval,"entries":200,"unix_s":at,"write_us":write_us,"resume_us":resume_us});
    if let Some((engine, _)) = pair {
        result["engine"] = engine.into();
    }
    println!("{result}");
}

#[tokio::main]
async fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .map(|n| n.parse().unwrap())
        .unwrap_or(3);
    assert!(rounds > 0);
    assert!(
        std::env::var_os("DURABLE_WASM_LIVE_NATS_URL").is_none(),
        "use a disposable broker for measurements"
    );
    if std::env::args().nth(2).as_deref() == Some("--compare") {
        let mut engines = std::env::args_os().skip(3);
        let before = engines.next().expect("baseline engine path");
        let after = engines.next().expect("candidate engine path");
        assert!(engines.next().is_none());
        let baseline = LiveServer::start_with_binary(before.into()).await;
        let candidate = LiveServer::start_with_binary(after.into()).await;
        for round in 0..rounds {
            for offset in 0..3 {
                let interval = [0, 50, 100][(round + offset) % 3];
                let origin = format!("checkpoint-pair-{round}-{offset}");
                let a = baseline.transport(Path::Nats, &origin).await;
                let b = candidate.transport(Path::Nats, &origin).await;
                let barrier = tokio::sync::Barrier::new(2);
                tokio::join!(
                    sample(a, Path::Nats, round, interval, Some(("before", &barrier))),
                    sample(b, Path::Nats, round, interval, Some(("after", &barrier))),
                );
            }
        }
        return;
    }
    // Run one round at a time to interleave different engine binaries
    // while keeping each pair's checkpoint and transport order identical.
    let first: usize = std::env::args()
        .nth(2)
        .map(|n| n.parse().unwrap())
        .unwrap_or(0);
    for round in first..first + rounds {
        let mut paths = Path::ALL;
        if round % 2 == 1 {
            paths.reverse();
        }
        for path in paths {
            let server = LiveServer::start().await;
            for offset in 0..3 {
                let interval = [0, 50, 100][(round + offset) % 3];
                let origin = format!("checkpoint-bench-{offset}");
                let transport = server.transport(path, &origin).await;
                sample(transport, path, round, interval, None).await;
            }
        }
    }
}
