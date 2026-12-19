mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::guests::{detach_then_await_guest, detached_guest, external_guest, rpc_guest};
use common::{LiveServer, Path};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::durable::{ArgsDigest, ChildIdentity};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::recorded::FLUSH_FUNCTION;
use durable_nats_sdk::wire::{DurablePromise, Value};
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig};
use durable_nats_wasm_worker::{Batch, Capture, Outcome, WasmWorker};
use serde_json::json;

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

fn digest_of(args: &[serde_json::Value]) -> ArgsDigest {
    let encoded: Vec<Value> = args.iter().map(|a| codec::encode(a).unwrap()).collect();
    ArgsDigest::of(&encoded).unwrap()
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

async fn created(promises: &PromiseClient, id: &str) -> DurablePromise {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Ok(promise) = promises.get(id).await {
            return promise;
        }
        assert!(Instant::now() < deadline, "{id} was never created");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn start_worker(
    server: &LiveServer,
    transport: &Arc<Transport>,
    registry: Registry,
    pid: &str,
) -> (u64, common::subscriptions::WorkerTask) {
    let config = WorkerConfig {
        nats_url: server.nats_url.clone(),
        group: "wasm".to_owned(),
        pid: pid.to_owned(),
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
    (cid, tokio::spawn(async move { worker.start().await }))
}

async fn run_all_scenarios(path: Path) {
    let server = LiveServer::start().await;
    let origin = match path {
        Path::Nats => "wasm-live-child-nats",
        Path::Connect => "wasm-live-child-connect",
    };
    let transport = server.transport(path, origin).await;
    let promises = PromiseClient::new(transport.clone());

    let rpc_remote = guest(&rpc_guest("double", "[21]", false), &transport);
    let rpc_inline = guest(&rpc_guest("local-double", "[21]", false), &transport);
    let failed_guest = rpc_guest("local-fail", "[]", false);
    let failed_child = guest(&failed_guest, &transport);
    let rpc_json = guest(&rpc_guest("remote", "[\"a\",1]", false), &transport);
    let detached = guest(&detached_guest("double", "[4]"), &transport);
    let detached_local = guest(&detached_guest("local-double", "[5]"), &transport);
    let awaiting = guest(&detach_then_await_guest("double", "[4]"), &transport);
    let external = guest(&external_guest("live-approval", true), &transport);
    let rejected = guest(&external_guest("live-declined", false), &transport);

    let mut guests = Registry::new();
    rpc_remote.register_effects(&mut guests);
    guests.register("local-double", |_, args| async move {
        let n = codec::decode::<i64>(&args[0]).unwrap().unwrap();
        codec::encode(&(n * 2))
    });
    guests.register("local-fail", |_, _| async {
        Err::<Value, _>(ClientError::Rejected("declined".into()))
    });
    register_guest(&mut guests, "failed-child", &failed_child);
    register_guest(&mut guests, "rpc-remote", &rpc_remote);
    register_guest(&mut guests, "rpc-inline", &rpc_inline);
    register_guest(&mut guests, "rpc-json", &rpc_json);
    register_guest(&mut guests, "detached", &detached);
    register_guest(&mut guests, "detached-local", &detached_local);
    register_guest(&mut guests, "awaiting", &awaiting);
    register_guest(&mut guests, "external", &external);
    register_guest(&mut guests, "rejected", &rejected);

    let mut services = Registry::new();
    services.register("double", |_, args| async move {
        let n = codec::decode::<i64>(&args[0]).unwrap().unwrap();
        codec::encode(&(n * 2))
    });
    services.register("remote", |_, args| async move {
        assert_eq!(args.len(), 2);
        codec::encode(&json!({"ok": true}))
    });

    let (guest_id, mut guest_loop) =
        start_worker(&server, &transport, guests, "wasm-live-guests").await;
    let (service_id, mut service_loop) =
        start_worker(&server, &transport, services, "wasm-live-services").await;
    server
        .wait_for_worker_tasks(
            "wasm",
            [
                ("wasm-live-guests", guest_id, &mut guest_loop),
                ("wasm-live-services", service_id, &mut service_loop),
            ],
        )
        .await;

    a_guest_rpc_runs_on_another_worker(&promises, &rpc_remote).await;
    a_guest_rpc_to_a_local_function_runs_inline(&promises, &rpc_inline).await;
    a_guest_rpc_passes_every_argument(&promises, &rpc_json).await;
    a_detached_start_runs_on_another_worker(&promises, &detached).await;
    a_detached_start_of_a_local_function_is_delivered(&promises, &detached_local).await;
    a_detached_handle_can_be_awaited_later(&promises, &awaiting).await;
    let pending =
        an_external_promise_is_resolved_by_a_client(&server, origin, &promises, &external).await;
    an_external_promise_is_rejected_by_a_client(&promises, &rejected).await;
    failed_child
        .start("live-failure", "failed-child", 0)
        .await
        .unwrap();
    let root = settled(&promises, "live-failure").await;
    assert!(root.is_resolved() && int(&root.value) < 0);
    assert!(promises.get("live-failure/0").await.unwrap().is_rejected());

    guest_loop.abort();
    service_loop.abort();
    let _ = tokio::join!(guest_loop, service_loop);
    let resolved = server.capture(origin, "live-external").await;
    let awaited = server.capture(origin, "live-awaiting").await;
    let failed = server.capture(origin, "live-failure").await;
    drop(server);

    let original = wat::parse_str(external_guest("live-approval", true)).unwrap();
    let other_target = wat::parse_str(external_guest("other-target", true)).unwrap();
    let report = Capture::parse(&pending)
        .unwrap()
        .replay(&original, Some(&other_target))
        .await;
    assert_eq!(
        report.original.outcome,
        Outcome::Frontier {
            position: "live-approval".into()
        }
    );
    assert_eq!(
        report.patch.unwrap().outcome,
        Outcome::Diverged {
            position: "live-external/0".into(),
            expected: "external(live-approval)".into(),
            observed: "external(other-target)".into(),
        }
    );

    for (bytes, module) in [
        (resolved, original),
        (
            awaited,
            wat::parse_str(detach_then_await_guest("double", "[4]")).unwrap(),
        ),
        (failed, wat::parse_str(failed_guest).unwrap()),
    ] {
        let report = Capture::parse(&bytes).unwrap().replay(&module, None).await;
        assert_eq!(report.original.outcome, Outcome::Match);
        assert_eq!(report.original.denied_writes, 0);
        assert_eq!(report.original.denied_subscriptions, 0);
    }
}

async fn a_guest_rpc_runs_on_another_worker(promises: &PromiseClient, worker: &WasmWorker) {
    worker.start("live-rpc", "rpc-remote", 0).await.unwrap();
    let root = settled(promises, "live-rpc").await;
    assert!(root.is_resolved(), "root: {root:?}");
    assert_eq!(int(&root.value), "42".len() as i64);

    let child = promises.get("live-rpc/0").await.unwrap();
    assert_eq!(
        ChildIdentity::of(&child),
        ChildIdentity::Function("double".into())
    );
    assert_eq!(int(&child.value), 42);
    assert_eq!(ArgsDigest::stored(&child), Some(digest_of(&[json!(21)])));
    assert_eq!(
        child.tags.get("workflow:target").map(String::as_str),
        Some("nats://workers.wasm")
    );
    assert!(promises.get("live-rpc/1").await.is_err());
}

async fn a_guest_rpc_to_a_local_function_runs_inline(
    promises: &PromiseClient,
    worker: &WasmWorker,
) {
    worker.start("live-inline", "rpc-inline", 0).await.unwrap();
    let root = settled(promises, "live-inline").await;
    assert!(root.is_resolved(), "root: {root:?}");

    let child = promises.get("live-inline/0").await.unwrap();
    assert_eq!(int(&child.value), 42);
    assert!(!child.tags.contains_key("workflow:target"));
}

async fn a_guest_rpc_passes_every_argument(promises: &PromiseClient, worker: &WasmWorker) {
    worker.start("live-json", "rpc-json", 0).await.unwrap();
    let root = settled(promises, "live-json").await;
    assert!(root.is_resolved(), "root: {root:?}");
    assert_eq!(int(&root.value), r#"{"ok":true}"#.len() as i64);
}

async fn a_detached_start_runs_on_another_worker(promises: &PromiseClient, worker: &WasmWorker) {
    worker.start("live-detached", "detached", 0).await.unwrap();
    let root = settled(promises, "live-detached").await;
    assert!(root.is_resolved(), "root: {root:?}");
    assert_eq!(int(&root.value), "live-detached/0".len() as i64);

    let child = settled(promises, "live-detached/0").await;
    assert!(child.is_resolved(), "child: {child:?}");
    assert_eq!(int(&child.value), 8);
    assert_eq!(
        ChildIdentity::of(&child),
        ChildIdentity::Function("double".into())
    );
    assert_eq!(ArgsDigest::stored(&child), Some(digest_of(&[json!(4)])));
}

async fn a_detached_start_of_a_local_function_is_delivered(
    promises: &PromiseClient,
    worker: &WasmWorker,
) {
    worker
        .start("live-detached-local", "detached-local", 0)
        .await
        .unwrap();
    let child = settled(promises, "live-detached-local/0").await;
    assert!(child.is_resolved(), "child: {child:?}");
    assert_eq!(int(&child.value), 10);
}

async fn a_detached_handle_can_be_awaited_later(promises: &PromiseClient, worker: &WasmWorker) {
    worker.start("live-awaiting", "awaiting", 0).await.unwrap();
    let root = settled(promises, "live-awaiting").await;
    assert!(root.is_resolved(), "root: {root:?}");
    assert_eq!(int(&root.value), "8".len() as i64);
    assert_eq!(
        int(&promises.get("live-awaiting/0").await.unwrap().value),
        8
    );
}

async fn an_external_promise_is_resolved_by_a_client(
    server: &LiveServer,
    origin: &str,
    promises: &PromiseClient,
    worker: &WasmWorker,
) -> Vec<u8> {
    worker.start("live-external", "external", 0).await.unwrap();
    let flush = created(promises, "live-external/0").await;
    assert_eq!(
        ChildIdentity::of(&flush),
        ChildIdentity::Function(FLUSH_FUNCTION.into())
    );
    assert_eq!(Batch::of_promise(&flush).unwrap().len(), 1);
    let waiting = created(promises, "live-approval").await;
    assert_eq!(
        waiting.tags.get("workflow:external").map(String::as_str),
        Some("true")
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!promises.get("live-external").await.unwrap().is_settled());
    let pending = server.capture(origin, "live-external").await;

    promises
        .resolve(
            "live-approval",
            codec::encode(&json!({"by": "client"})).unwrap(),
        )
        .await
        .unwrap();
    let root = settled(promises, "live-external").await;
    assert!(root.is_resolved(), "root: {root:?}");
    assert_eq!(int(&root.value), r#"{"by":"client"}"#.len() as i64);
    assert!(promises.get("live-external/1").await.is_err());
    pending
}

async fn an_external_promise_is_rejected_by_a_client(
    promises: &PromiseClient,
    worker: &WasmWorker,
) {
    promises
        .create(CreateOptions::new("live-declined", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    promises
        .reject("live-declined", codec::encode(&"declined").unwrap())
        .await
        .unwrap();
    worker.start("live-rejected", "rejected", 0).await.unwrap();
    let root = settled(promises, "live-rejected").await;
    assert!(root.is_resolved(), "root: {root:?}");
    assert_eq!(int(&root.value), -("\"declined\"".len() as i64));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn child_runs_over_nats_against_the_real_server() {
    run_all_scenarios(Path::Nats).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn child_runs_over_connect_rpc_against_the_real_server() {
    run_all_scenarios(Path::Connect).await;
}
