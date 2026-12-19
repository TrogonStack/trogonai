mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{ChildIdSequencer, DurableEngine, EffectsCache};
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::{task_release, PromiseClient};
use durable_nats_sdk::worker::process_task;
use durable_nats_wasm_worker::{
    Body, Capture, HttpClient, HttpDenial, HttpError, HttpFailure, HttpOutcome, HttpRequest,
    HttpResponse, HttpStatus, Outcome, WasmWorker,
};
use serde_json::json;
use tokio::sync::Notify;

// The component returns the HTTP status or -(1 + the error variant index).
// It checks the response body and interrupted child ID inside the guest.
const GUEST: &str = r#"
(component
  (type $workflow (instance
    (type $bytes (list u8))
    (type $response (record (field "status" u16) (field "body" $bytes)))
    (export "http-response" (type $ok (eq $response)))
    (type $error (variant (case "transport" string) (case "denied" string)
                          (case "interrupted" string) (case "response-too-large")))
    (export "http-error" (type $err (eq $error)))
    (type $result (result $ok (error $err)))
    (export "next-provider-key" (func (result string)))
    (export "http" (func (param "method" string) (param "url" string)
                         (param "body" $bytes) (result $result)))))
  (import "durable:nats/workflow@1.0.0" (instance $host (type $workflow)))
  (alias export $host "http" (func $http))
  (core module $heap
    (memory (export "memory") 1)
    (func (export "realloc") (param i32 i32 i32 i32) (result i32) i32.const 128))
  (core instance $mem (instantiate $heap))
  (alias core export $mem "memory" (core memory $memory))
  (alias core export $mem "realloc" (core func $realloc))
  (core func $key (canon lower (func $host "next-provider-key")
    (memory $memory) (realloc $realloc)))
  (core func $send (canon lower (func $http)
    (memory $memory) (realloc $realloc)))
  (core module $guest
    (import "m" "memory" (memory 1))
    (import "m" "key" (func $key (param i32)))
    (import "m" "send" (func $send (param i32 i32 i32 i32 i32 i32 i32)))
    (data (i32.const 0) "POSThttps://example.test/charge")
    (func (export "run") (param i64) (result i64)
      (local $payload i32) (local $len i32) (local $tag i32)
      (local $first i64)
      (call $key (i32.const 40))
      (local.set $first (i64.load offset=4 (i32.load (i32.const 40))))
      (call $send (i32.const 0) (i32.const 4) (i32.const 4) (i32.const 27)
                  (i32.load (i32.const 40)) (i32.load (i32.const 44)) (i32.const 64))
      ;; Both arms put a list or string at offset 8 in the indirect result.
      (local.set $payload (i32.load (i32.const 72)))
      (local.set $len (i32.load (i32.const 76)))
      (if (i32.eqz (local.get $len)) (then unreachable))
      (if (i32.eqz (i32.load8_u (i32.const 64))) (then
        (if (i32.ne (local.get $len) (i32.const 4)) (then unreachable))
        (if (i32.ne (i32.load (local.get $payload)) (i32.const 0x79737562)) (then unreachable)) ;; busy
        ;; The next child must have a different digest after this dispatch.
        (call $key (i32.const 40))
        (if (i64.eq (local.get $first) (i64.load offset=4 (i32.load (i32.const 40)))) (then unreachable))
        (return (i64.load16_u (i32.const 68)))))
      (local.set $tag (i32.load8_u (i32.const 68)))
      (if (i32.eq (local.get $tag) (i32.const 2)) (then
        (if (i32.ne (local.get $len) (i32.const 5)) (then unreachable))
        (if (i32.ne (i32.load (local.get $payload)) (i32.const 0x2f6e7572)) (then unreachable)) ;; run/
        (if (i32.ne (i32.load8_u offset=4 (local.get $payload)) (i32.const 48)) (then unreachable))))
      (i64.sub (i64.const -1) (i64.extend_i32_u (local.get $tag)))))
  (core instance $app (instantiate $guest (with "m" (instance
    (export "memory" (memory $memory))
    (export "key" (func $key))
    (export "send" (func $send))))))
  (alias core export $app "run" (core func $run))
  (func (export "run") (param "input" s64) (result s64) (canon lift (core func $run))))
"#;

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Response,
    Transport,
    Denied,
    Interrupted,
}

struct Provider {
    case: Case,
    attempts: AtomicUsize,
    dispatched: Notify,
    release: Notify,
}

impl Provider {
    fn new(case: Case) -> Self {
        Self {
            case,
            attempts: AtomicUsize::new(0),
            dispatched: Notify::new(),
            release: Notify::new(),
        }
    }
}

#[async_trait]
impl HttpClient for Provider {
    async fn send(&self, request: &HttpRequest) -> Result<HttpResponse, HttpError> {
        assert_eq!(request.method.as_str(), "POST");
        assert_eq!(request.url.as_str(), "https://example.test/charge");
        let key = durable_nats_sdk::ProviderKey::from_parts("test", "run", "run/0");
        assert_eq!(request.body.as_bytes(), key.as_str().as_bytes());
        assert_eq!(
            self.attempts.fetch_add(1, Ordering::SeqCst),
            0,
            "duplicate dispatch"
        );
        if self.case == Case::Interrupted {
            self.dispatched.notify_one();
            self.release.notified().await;
        }
        match self.case {
            Case::Response | Case::Interrupted => Ok(HttpResponse {
                status: HttpStatus::new(503),
                body: Body::new(b"busy".to_vec()),
            }),
            Case::Transport => Err(HttpError::Failed(HttpFailure::new("connection lost"))),
            Case::Denied => unreachable!("the default policy handles denial"),
        }
    }
}

async fn version(transport: &Transport, id: &str) -> i32 {
    let task = transport.send("task.get", json!({"id": id})).await.unwrap();
    task.data["task"]["version"].as_i64().unwrap() as i32
}

async fn run(worker: &WasmWorker, transport: &Arc<Transport>, id: &str, pid: &str) {
    process_task(
        Arc::new(worker.registry("wf")),
        transport.clone(),
        id,
        version(transport, id).await,
        pid,
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .unwrap();
}

async fn exercise(case: Case, expected: i64) {
    let wasm = wat::parse_str(GUEST).unwrap();
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let promises = PromiseClient::new(transport.clone());
    let provider = Arc::new(Provider::new(case));
    let worker = || {
        let worker = WasmWorker::new(&wasm, transport.clone()).unwrap();
        if case == Case::Denied {
            worker
        } else {
            worker.http_client(provider.clone())
        }
    };

    let first = worker();
    first.start("run", "wf", 0).await.unwrap();
    if case == Case::Interrupted {
        // Drop the first task while its HTTP call is still awaiting a response.
        tokio::select! {
            () = run(&first, &transport, "run", "worker-a") => panic!("task finished before dispatch"),
            () = provider.dispatched.notified() => (),
            () = tokio::time::sleep(Duration::from_secs(10)) => panic!("missing dispatch"),
        }
        assert!(promises.get("run/0").await.unwrap().is_pending());
        task_release(&transport, "run", version(&transport, "run").await)
            .await
            .unwrap();
        run(&worker(), &transport, "run", "worker-b").await;
    } else {
        run(&first, &transport, "run", "worker-a").await;
    }

    check_outcome(&promises, &wasm, case, expected).await;
    assert_eq!(
        provider.attempts.load(Ordering::SeqCst),
        usize::from(case != Case::Denied)
    );
}

async fn check_outcome(promises: &PromiseClient, wasm: &[u8], case: Case, expected: i64) {
    let root = promises.get("run").await.unwrap();
    assert!(root.is_resolved(), "{root:?}");
    assert_eq!(codec::decode::<i64>(&root.value).unwrap(), Some(expected));
    let child = promises.get("run/0").await.unwrap();
    if case == Case::Interrupted {
        assert!(child.is_rejected());
        assert_eq!(
            child.value.headers.as_ref().unwrap()["workflow:error"],
            "interrupted"
        );
    } else {
        assert!(child.is_resolved());
        let outcome = codec::decode::<HttpOutcome>(&child.value).unwrap().unwrap();
        match case {
            Case::Response => {
                assert!(matches!(outcome, HttpOutcome::Response(r) if r.status.get() == 503))
            }
            Case::Transport => assert!(
                matches!(outcome, HttpOutcome::Failure { message } if message.message() == "connection lost")
            ),
            Case::Denied => assert_eq!(
                outcome,
                HttpOutcome::Denied {
                    reason: HttpDenial::HostNotAllowed
                }
            ),
            Case::Interrupted => unreachable!(),
        }
    }

    let snapshot = json!({
        "version": 1, "origin": "test", "revision": 1,
        "root": root, "children": [child], "references": []
    });
    let capture = Capture::parse(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
    let replay = capture.replay(wasm, None).await.original;
    assert_eq!(replay.outcome, Outcome::Match);
    assert_eq!((replay.denied_writes, replay.denied_subscriptions), (0, 0));
}

async fn competing_attempts(winner: Case, expected: i64) {
    let wasm = wat::parse_str(GUEST).unwrap();
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let promises = PromiseClient::new(transport.clone());
    let provider = Arc::new(Provider::new(Case::Interrupted));
    let worker = WasmWorker::new(&wasm, transport.clone())
        .unwrap()
        .http_client(provider.clone());
    worker.start("run", "wf", 0).await.unwrap();
    let param = promises.get("run").await.unwrap().param;
    let load_context = || async {
        let cache = Arc::new(EffectsCache::new());
        DurableEngine::new(transport.clone())
            .load_cache("run", &cache)
            .await
            .unwrap();
        Context::new(
            "run",
            0,
            0,
            cache,
            Arc::new(ChildIdSequencer::new()),
            Arc::new(worker.registry("wf")),
            transport.clone(),
            Arc::new(DependencyMap::new()),
        )
    };
    let first = worker.execute(load_context().await, vec![param.clone()]);
    tokio::pin!(first);
    tokio::select! {
        result = &mut first => panic!("task finished before dispatch: {result:?}"),
        () = provider.dispatched.notified() => (),
        () = tokio::time::sleep(Duration::from_secs(10)) => panic!("missing dispatch"),
    }
    // Snapshot the pending child before either attempt can settle it.
    assert!(promises.get("run/0").await.unwrap().is_pending());
    let replacement = worker.execute(load_context().await, vec![param]);
    let (original, retry) = if winner == Case::Response {
        provider.release.notify_one();
        (first.await, replacement.await)
    } else {
        let retry = replacement.await;
        provider.release.notify_one();
        (first.await, retry)
    };
    let original = original.expect("original attempt must return the retained HTTP outcome");
    let retry = retry.expect("replacement must return the retained HTTP outcome");
    assert_eq!(original.output, expected);
    assert_eq!(retry.output, expected);
    promises
        .resolve("run", codec::encode(&retry.output).unwrap())
        .await
        .unwrap();
    check_outcome(&promises, &wasm, winner, expected).await;
    assert_eq!(provider.attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn competing_http_attempts_keep_the_response_when_interruption_loses() {
    competing_attempts(Case::Response, 503).await;
}

#[tokio::test]
async fn competing_http_attempts_keep_the_interruption_when_the_response_is_late() {
    competing_attempts(Case::Interrupted, -3).await;
}

#[tokio::test]
async fn http_503_returns_a_typed_response_with_body() {
    exercise(Case::Response, 503).await;
}

#[tokio::test]
async fn transport_failure_is_a_recorded_http_error() {
    exercise(Case::Transport, -1).await;
}

#[tokio::test]
async fn default_policy_denial_is_distinct_from_transport_failure() {
    exercise(Case::Denied, -2).await;
}

#[tokio::test]
async fn interrupted_http_returns_the_original_child_id_without_resending() {
    exercise(Case::Interrupted, -3).await;
}

struct Inventory {
    dispatched: Notify,
    orders: AtomicUsize,
    lookups: AtomicUsize,
    key: String,
    expired: bool,
    oversized_reply: bool,
}

#[async_trait]
impl HttpClient for Inventory {
    async fn send(&self, request: &HttpRequest) -> Result<HttpResponse, HttpError> {
        let base = "https://inventory.example.test/reservations";
        let receipt = format!("{}:42", self.key);
        match request.method.as_str() {
            "POST" => {
                assert_eq!(request.url.as_str(), base);
                assert_eq!(request.body.as_bytes(), receipt.as_bytes());
                assert_eq!(self.orders.fetch_add(1, Ordering::SeqCst), 0);
                if self.oversized_reply {
                    // The provider accepted the order before the client refused its body.
                    return Err(HttpDenial::ResponseTooLarge.into());
                }
                self.dispatched.notify_one();
                std::future::pending().await
            }
            "GET" => {
                assert_eq!(request.url.as_str(), format!("{base}/{}", self.key));
                assert_eq!(self.orders.load(Ordering::SeqCst), 1);
                if self.lookups.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(HttpFailure::new("lookup unavailable").into());
                }
                Ok(HttpResponse {
                    status: HttpStatus::new(if self.expired { 410 } else { 200 }),
                    body: Body::new(receipt.into_bytes()),
                })
            }
            _ => panic!("unexpected method"),
        }
    }
}

#[tokio::test]
#[ignore = "requires the compiled WIT guest, Docker and the engine"]
async fn rust_guest_reconciles_the_same_key_after_worker_replacement() {
    let wasm = std::fs::read("examples/wit-guest/target/wit-guest.wasm").unwrap();
    let server = common::LiveServer::start().await;
    let mut keys = std::collections::HashSet::new();
    for (path, origin, id, expired) in [
        (common::Path::Nats, "wit-a", "run", false),
        (common::Path::Connect, "wit-b", "run", true),
        (common::Path::Connect, "wit-a", "other", true),
    ] {
        let transport = server.transport(path, origin).await;
        let key =
            durable_nats_sdk::ProviderKey::from_parts(origin, id, format!("{id}/0")).to_string();
        assert!(keys.insert(key.clone()));
        let provider = Arc::new(Inventory {
            dispatched: Notify::new(),
            orders: AtomicUsize::new(0),
            lookups: AtomicUsize::new(0),
            key,
            expired,
            oversized_reply: false,
        });
        let worker = || {
            WasmWorker::new(&wasm, transport.clone())
                .unwrap()
                .http_client(provider.clone())
        };
        let first = worker();
        first.start(id, "wf", 42).await.unwrap();
        tokio::select! {
            () = run(&first, &transport, id, "worker-a") => panic!("completed before dispatch"),
            () = provider.dispatched.notified() => (),
            () = tokio::time::sleep(Duration::from_secs(10)) => panic!("missing dispatch"),
        }
        drop(first);
        task_release(&transport, id, version(&transport, id).await)
            .await
            .unwrap();
        run(&worker(), &transport, id, "worker-b").await;
        let promises = PromiseClient::new(transport);
        let root = promises.get(id).await.unwrap();
        assert!(root.is_resolved(), "{root:?}");
        assert_eq!(
            codec::decode::<i64>(&root.value).unwrap(),
            Some(if expired { -1 } else { 42 })
        );
        assert_eq!(provider.orders.load(Ordering::SeqCst), 1);
        assert_eq!(provider.lookups.load(Ordering::SeqCst), 2);
        let capture = Capture::parse(&server.capture(origin, id).await).unwrap();
        let replay = capture.replay(&wasm, None).await.original;
        assert_eq!(replay.outcome, Outcome::Match);
        assert_eq!((replay.denied_writes, replay.denied_subscriptions), (0, 0));
    }
}

#[tokio::test]
#[ignore = "requires the compiled WIT guest, Docker and the engine"]
async fn rust_guest_reconciles_an_oversized_post_response_without_resending() {
    let wasm = std::fs::read("examples/wit-guest/target/wit-guest.wasm").unwrap();
    let server = common::LiveServer::start().await;
    for (path, origin, expired) in [
        (common::Path::Nats, "large-confirmed", false),
        (common::Path::Connect, "large-expired", true),
    ] {
        let transport = server.transport(path, origin).await;
        let provider = Arc::new(Inventory {
            dispatched: Notify::new(),
            orders: AtomicUsize::new(0),
            lookups: AtomicUsize::new(0),
            key: durable_nats_sdk::ProviderKey::from_parts(origin, "run", "run/0").to_string(),
            expired,
            oversized_reply: true,
        });
        let worker = WasmWorker::new(&wasm, transport.clone())
            .unwrap()
            .http_client(provider.clone());
        worker.start("run", "wf", 42).await.unwrap();
        run(&worker, &transport, "run", "worker").await;
        let promises = PromiseClient::new(transport.clone());
        let root = promises.get("run").await.unwrap();
        assert!(root.is_resolved());
        assert_eq!(
            codec::decode::<i64>(&root.value).unwrap(),
            Some(if expired { -1 } else { 42 })
        );
        let post = promises.get("run/0").await.unwrap();
        assert_eq!(
            codec::decode::<HttpOutcome>(&post.value).unwrap(),
            Some(HttpOutcome::Denied {
                reason: HttpDenial::ResponseTooLarge
            })
        );
        let capture = Capture::parse(&server.capture(origin, "run").await).unwrap();
        assert_eq!(
            capture.replay(&wasm, None).await.original.outcome,
            Outcome::Match
        );
        assert_eq!(provider.orders.load(Ordering::SeqCst), 1);
        assert_eq!(provider.lookups.load(Ordering::SeqCst), 2);

        let denied = WasmWorker::new(&wasm, transport.clone()).unwrap();
        denied.start("blocked", "wf", 42).await.unwrap();
        run(&denied, &transport, "blocked", "worker").await;
        let blocked = promises.get("blocked").await.unwrap();
        assert_eq!(codec::decode::<i64>(&blocked.value).unwrap(), Some(-2));
        let snapshot: serde_json::Value =
            serde_json::from_slice(&server.capture(origin, "blocked").await).unwrap();
        assert_eq!(
            snapshot["children"].as_array().unwrap().len(),
            1,
            "denied dispatch must skip lookup"
        );
    }
}
