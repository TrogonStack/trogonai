mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{LiveServer, Path};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{ChildIdSequencer, DurableEngine, EffectsCache, ParamHeaders};
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::worker::Registry;
use durable_nats_wasm_worker::{BatchCap, Limits, WasmWorker, JOURNAL_HEADER};

const STEP_LIMIT: Duration = Duration::from_secs(8);

fn pairs_guest(pairs: usize) -> String {
    format!(
        r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "random" (func $random (result f64)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (local $i i32)
    (loop $again
      (drop (call $now))
      (drop (call $random))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $again (i32.lt_u (local.get $i) (i32.const {pairs}))))
    (call $call (i32.const 0) (i32.const 6) (local.get $input))))
"#
    )
}

async fn context(transport: &Arc<Transport>, run_id: &str) -> Result<Context, String> {
    let cache = Arc::new(EffectsCache::new());
    DurableEngine::new(transport.clone())
        .load_cache(run_id, &cache)
        .await
        .map_err(|e| format!("load journal: {e}"))?;
    let mut registry = Registry::new();
    registry.register("double", |_, args| async move {
        let n = codec::decode::<i64>(&args[0]).unwrap().unwrap();
        codec::encode(&(n * 2))
    });
    Ok(Context::new(
        run_id,
        0,
        0,
        cache,
        Arc::new(ChildIdSequencer::new()),
        Arc::new(registry),
        transport.clone(),
        Arc::new(DependencyMap::new()),
    ))
}

#[derive(Debug, Clone)]
struct Probe {
    header_bytes: usize,
}

async fn header_probe(
    promises: &PromiseClient,
    label: &str,
    bytes: usize,
) -> Result<Probe, String> {
    let id = format!("probe-{label}-{bytes}");
    let header = ParamHeaders::new().with(JOURNAL_HEADER, "x".repeat(bytes));
    let create = CreateOptions::new(&id, i64::MAX).param(header.apply(Default::default()));
    tokio::time::timeout(STEP_LIMIT, promises.create(create))
        .await
        .map_err(|_| "timeout on create".to_owned())?
        .map_err(|e| format!("create: {e}"))?;
    let stored = tokio::time::timeout(STEP_LIMIT, promises.get(&id))
        .await
        .map_err(|_| "timeout on get".to_owned())?
        .map_err(|e| format!("get: {e}"))?;
    let held = ParamHeaders::of(&stored)
        .get(JOURNAL_HEADER)
        .map(str::len)
        .unwrap_or(0);
    if held != bytes {
        return Err(format!("stored {held} bytes, sent {bytes}"));
    }
    Ok(Probe { header_bytes: held })
}

async fn guest_probe(
    transport: &Arc<Transport>,
    promises: &PromiseClient,
    label: &str,
    values: usize,
) -> Result<Probe, String> {
    let run_id = format!("guest-{label}-{values}");
    let wasm = wat::parse_str(pairs_guest(values / 2)).map_err(|e| e.to_string())?;
    let worker = WasmWorker::new(&wasm, transport.clone())
        .map_err(|e| e.to_string())?
        .limits(Limits {
            batch: BatchCap::new(values + 1).unwrap(),
            ..Limits::default()
        });
    worker
        .start(&run_id, "wf", 1)
        .await
        .map_err(|e| format!("start: {e}"))?;

    let live = tokio::time::timeout(
        STEP_LIMIT,
        worker.execute(
            context(transport, &run_id).await?,
            vec![codec::encode(&1i64).unwrap()],
        ),
    )
    .await
    .map_err(|_| "timeout on live attempt".to_owned())?
    .map_err(|e| format!("live attempt: {e}"))?;

    let replay = tokio::time::timeout(
        STEP_LIMIT,
        worker.execute(
            context(transport, &run_id).await?,
            vec![codec::encode(&1i64).unwrap()],
        ),
    )
    .await
    .map_err(|_| "timeout on replay".to_owned())?
    .map_err(|e| format!("replay: {e}"))?;
    if live != replay {
        return Err(format!(
            "replay differs from the live attempt: {live:?} vs {replay:?}"
        ));
    }

    let call = promises
        .get(&format!("{run_id}/0"))
        .await
        .map_err(|e| format!("get call child: {e}"))?;
    let held = ParamHeaders::of(&call)
        .get(JOURNAL_HEADER)
        .map(str::len)
        .unwrap_or(0);
    Ok(Probe { header_bytes: held })
}

struct Frontier {
    largest_ok: usize,
    ok: Option<Probe>,
    first_failure: Option<(usize, String)>,
}

async fn find_frontier<F, Fut>(start: usize, ceiling: usize, step: usize, mut probe: F) -> Frontier
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = Result<Probe, String>>,
{
    let mut ok: Option<Probe> = None;
    let mut lo = 0usize;
    let mut hi: Option<(usize, String)> = None;
    let mut n = start;
    while n <= ceiling {
        let outcome = probe(n).await;
        println!("probe {n}: {outcome:?}");
        match outcome {
            Ok(p) => {
                lo = n;
                ok = Some(p);
                n *= 2;
            }
            Err(e) => {
                hi = Some((n, e));
                break;
            }
        }
    }
    if let Some((mut failed, mut why)) = hi.clone() {
        while failed - lo > step {
            let mid = lo + (failed - lo) / 2;
            let mid = mid - mid % 2;
            let outcome = probe(mid).await;
            println!("probe {mid}: {outcome:?}");
            match outcome {
                Ok(p) => {
                    lo = mid;
                    ok = Some(p);
                }
                Err(e) => {
                    failed = mid;
                    why = e;
                }
            }
        }
        hi = Some((failed, why));
    }
    Frontier {
        largest_ok: lo,
        ok,
        first_failure: hi,
    }
}

fn report(kind: &str, path: Path, unit: &str, f: &Frontier) {
    println!(
        "MEASURED {kind} path={path:?} largest_ok={} {unit} header_bytes_at_largest_ok={:?} first_failure={:?}",
        f.largest_ok,
        f.ok.as_ref().map(|p| p.header_bytes),
        f.first_failure
    );
}

async fn measure(path: Path) -> (Frontier, Frontier) {
    let label = format!("{path:?}").to_lowercase();

    let raw = find_frontier(1024, 64 * 1024 * 1024, 1024, |bytes| {
        let label = label.clone();
        async move {
            let server = LiveServer::start().await;
            let transport = server.transport(path, "wasm-limits").await;
            header_probe(&PromiseClient::new(transport), &label, bytes).await
        }
    })
    .await;
    report("raw_header", path, "bytes", &raw);

    let guest = find_frontier(256, 4_194_304, 128, |values| {
        let label = label.clone();
        async move {
            let server = LiveServer::start().await;
            let transport = server.transport(path, "wasm-limits").await;
            let promises = PromiseClient::new(transport.clone());
            guest_probe(&transport, &promises, &label, values).await
        }
    })
    .await;
    report("guest_batch", path, "values", &guest);

    (raw, guest)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn measure_the_batch_limit_over_nats() {
    let (raw, guest) = measure(Path::Nats).await;
    assert!(raw.largest_ok >= 64 * 1024);
    assert!(guest.largest_ok >= 256);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn measure_the_batch_limit_over_connect_rpc() {
    let (raw, guest) = measure(Path::Connect).await;
    assert!(raw.largest_ok >= 64 * 1024);
    assert!(guest.largest_ok >= 256);
}
