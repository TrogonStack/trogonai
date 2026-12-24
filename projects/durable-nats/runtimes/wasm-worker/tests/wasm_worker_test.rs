use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{
    ArgsDigest, ChildIdSequencer, ChildIdentity, DurableEngine, EffectsCache, ParamHeaders,
};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::recorded::{EpochMillis, FLUSH_FUNCTION, NOW_FUNCTION, RANDOM_FUNCTION};
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::{process_task, Registry};
use durable_nats_wasm_worker::{
    Batch, BatchCap, BatchEntry, Body, ByteLimit, Fuel, HostRule, HostValue, HttpClient,
    HttpDenial, HttpError, HttpFailure, HttpMethod, HttpOutcome, HttpPolicy, HttpRequest,
    HttpResponse, HttpStatus, HttpUrl, Limits, MemoryCap, ModuleCache, ModuleHash, WasmWorker,
    HTTP_FUNCTION, JOURNAL_HEADER, MODULE_TAG,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const MAIN: &str = r#"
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

const MAIN_WITH_SLEEP: &str = r#"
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
    (local.set $d (call $call (i32.const 0) (i32.const 6) (local.get $input)))
    (call $sleep (i64.const 3600000))
    (i64.add (i64.add (local.get $t) (local.get $d))
             (i64.trunc_f64_s (f64.mul (local.get $r) (f64.const 1000))))))
"#;

const RANDOM_FIRST: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "random" (func $random (result f64)))
  (func (export "run") (param $input i64) (result i64)
    (drop (call $random))
    (call $now)))
"#;

const AMBIENT_CLOCK: &str = r#"
(module
  (import "wasi_snapshot_preview1" "clock_time_get" (func (param i32 i64 i32) (result i32)))
  (func (export "run") (param i64) (result i64) (local.get 0)))
"#;

struct Harness {
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl Harness {
    fn new() -> Self {
        let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
        Self {
            promises: PromiseClient::new(transport.clone()),
            transport,
        }
    }

    fn worker(&self, wat: &str) -> WasmWorker {
        let wasm = wat::parse_str(wat).expect("valid wat");
        WasmWorker::new(&wasm, self.transport.clone()).expect("compile")
    }

    async fn unpinned_root(&self, run_id: &str, input: i64) {
        self.promises
            .create(
                CreateOptions::new(run_id, i64::MAX)
                    .param(codec::encode(&vec![input]).unwrap())
                    .tag("workflow:fn", "wf")
                    .tag("workflow:wasm-journal", "1"),
            )
            .await
            .unwrap();
    }

    async fn context(&self, run_id: &str) -> Context {
        self.build_context(run_id, Registry::new()).await
    }

    async fn context_with(&self, worker: &WasmWorker, run_id: &str) -> Context {
        let mut registry = Registry::new();
        worker.register_effects(&mut registry);
        self.build_context(run_id, registry).await
    }

    async fn build_context(&self, run_id: &str, mut registry: Registry) -> Context {
        let cache = Arc::new(EffectsCache::new());
        DurableEngine::new(self.transport.clone())
            .load_cache(run_id, &cache)
            .await
            .expect("load journal");
        registry.register("double", |_, args| async move {
            let n = codec::decode::<i64>(&args[0]).unwrap().unwrap();
            codec::encode(&(n * 2))
        });
        registry.register("fail", |_, _| async {
            Err::<Value, _>(ClientError::Rejected("nope".into()))
        });
        Context::new(
            run_id,
            0,
            0,
            cache,
            Arc::new(ChildIdSequencer::new()),
            Arc::new(registry),
            self.transport.clone(),
            Arc::new(DependencyMap::new()),
        )
    }

    async fn child_exists(&self, id: &str) -> bool {
        self.promises.get(id).await.is_ok()
    }

    async fn run_task(&self, registry: &Arc<Registry>, id: &str) {
        let resp = self
            .transport
            .send("task.get", serde_json::json!({ "id": id }))
            .await
            .expect("task.get");
        let version = resp.data["task"]["version"].as_i64().unwrap() as i32;
        process_task(
            registry.clone(),
            self.transport.clone(),
            id,
            version,
            "pid",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
        .expect("process_task");
    }
}

fn int(value: &Value) -> i64 {
    codec::decode::<i64>(value).unwrap().unwrap()
}

const NOW_THEN_SLEEP: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "sleep" (func $sleep (param i64)))
  (func (export "run") (param $input i64) (result i64)
    (local $t i64)
    (local.set $t (call $now))
    (call $sleep (i64.const 3600000))
    (local.get $t)))
"#;

const NOW_THEN_CALL: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (drop (call $now))
    (call $call (i32.const 0) (i32.const 6) (local.get $input))))
"#;

const NOW_RANDOM_NOW_THEN_CALL: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "random" (func $random (result f64)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (drop (call $now))
    (drop (call $random))
    (drop (call $now))
    (call $call (i32.const 0) (i32.const 6) (local.get $input))))
"#;

const THREE_NOWS_THEN_CALL: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (drop (call $now))
    (drop (call $now))
    (drop (call $now))
    (call $call (i32.const 0) (i32.const 6) (local.get $input))))
"#;

const TWO_NOWS_THEN_CALL: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (drop (call $now))
    (drop (call $now))
    (call $call (i32.const 0) (i32.const 6) (local.get $input))))
"#;

const NOW_RANDOM_THEN_TRAP: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "random" (func $random (result f64)))
  (func (export "run") (param $input i64) (result i64)
    (drop (call $now))
    (drop (call $random))
    unreachable))
"#;

const CALL_THEN_NOW: &str = r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (drop (call $call (i32.const 0) (i32.const 6) (local.get $input)))
    (call $now)))
"#;

const VERSIONED_CALL: &str = r#"
(module
  (import "durable" "version" (func $version (param i32 i32 i32) (result i32)))
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (data (i32.const 16) "feature")
  (func (export "run") (param $input i64) (result i64)
    (local $v i32)
    (local.set $v (call $version (i32.const 16) (i32.const 7) (i32.const 2)))
    (i64.add
      (i64.mul (i64.extend_i32_u (local.get $v)) (i64.const 1000))
      (call $call (i32.const 0) (i32.const 6) (local.get $input)))))
"#;

const PLAIN_CALL: &str = r#"
(module
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (call $call (i32.const 0) (i32.const 6) (local.get $input))))
"#;

const VERSION_ONLY: &str = r#"
(module
  (import "durable" "version" (func $version (param i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 16) "feature")
  (func (export "run") (param $input i64) (result i64)
    (i64.extend_i32_u (call $version (i32.const 16) (i32.const 7) (i32.const 2)))))
"#;

const SPIN: &str = r#"
(module
  (func (export "run") (param i64) (result i64)
    (loop $forever (br $forever))
    (i64.const 0)))
"#;

const CALL_THEN_SPIN: &str = r#"
(module
  (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
  (memory (export "memory") 1)
  (data (i32.const 0) "double")
  (func (export "run") (param $input i64) (result i64)
    (drop (call $call (i32.const 0) (i32.const 6) (local.get $input)))
    (loop $forever (br $forever))
    (i64.const 0)))
"#;

const GROW_FOREVER: &str = r#"
(module
  (memory (export "memory") 1)
  (func (export "run") (param i64) (result i64)
    (loop $grow
      (drop (memory.grow (i32.const 1)))
      (br $grow))
    (i64.const 0)))
"#;

const BIG_INITIAL_MEMORY: &str = r#"
(module
  (memory (export "memory") 4)
  (func (export "run") (param i64) (result i64) (local.get 0)))
"#;

const TRAP: &str = r#"
(module
  (func (export "run") (param i64) (result i64) unreachable))
"#;

fn try_call_guest(function: &str) -> String {
    format!(
        r#"
(module
  (import "durable" "try_call" (func $try (param i32 i32 i64 i32) (result i32)))
  (import "durable" "outcome_len" (func $len (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "{function}")
  (func (export "run") (param $input i64) (result i64)
    (if (result i64)
      (i32.eqz (call $try (i32.const 0) (i32.const {len}) (local.get $input) (i32.const 256)))
      (then (i64.load (i32.const 256)))
      (else (i64.sub (i64.const 0) (i64.extend_i32_u (call $len)))))))
"#,
        len = function.len()
    )
}

fn http_guest(url: &str, with_now: bool) -> String {
    let now = if with_now { "(drop (call $now))" } else { "" };
    format!(
        r#"
(module
  (import "durable" "now" (func $now (result i64)))
  (import "durable" "http" (func $http (param i32 i32 i32 i32 i32 i32) (result i32)))
  (import "durable" "outcome_len" (func $len (result i32)))
  (import "durable" "outcome_read" (func $read (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "GET")
  (data (i32.const 16) "{url}")
  (func (export "run") (param $input i64) (result i64)
    (local $status i32) (local $len i32)
    {now}
    (local.set $status
      (call $http (i32.const 0) (i32.const 3) (i32.const 16) (i32.const {ulen})
                  (i32.const 0) (i32.const 0)))
    (local.set $len (call $len))
    (drop (call $read (i32.const 2048) (i32.const 64)))
    (i64.add
      (i64.add
        (i64.mul (i64.extend_i32_s (local.get $status)) (i64.const 1000000))
        (i64.mul (i64.extend_i32_u (local.get $len)) (i64.const 1000)))
      (i64.load8_u (i32.const 2048)))))
"#,
        ulen = url.len()
    )
}

struct ScriptedClient {
    calls: AtomicUsize,
    seen: Mutex<Vec<HttpRequest>>,
    answer: Result<HttpResponse, HttpFailure>,
}

impl ScriptedClient {
    fn answering(status: u16, body: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            answer: Ok(HttpResponse {
                status: HttpStatus::new(status),
                body: Body::new(body.as_bytes().to_vec()),
            }),
        })
    }

    fn failing(message: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            answer: Err(HttpFailure::new(message)),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl HttpClient for ScriptedClient {
    async fn send(&self, request: &HttpRequest) -> Result<HttpResponse, HttpError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(request.clone());
        self.answer.clone().map_err(Into::into)
    }
}

async fn serve_hello() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hello", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buf = vec![0u8; 4096];
            let mut read = 0;
            loop {
                let n = socket.read(&mut buf[read..]).await.unwrap();
                read += n;
                if n == 0 || buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let reply = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
            socket.write_all(reply.as_bytes()).await.unwrap();
            socket.shutdown().await.ok();
        }
    });
    (url, hits)
}

fn local_rule(authority: &str) -> HostRule {
    HostRule::parse(authority)
        .unwrap()
        .including_private_addresses()
}

fn args(input: i64) -> Vec<Value> {
    vec![codec::encode(&vec![input]).unwrap()]
}

fn batch_of(promise: &durable_nats_sdk::wire::DurablePromise) -> Batch {
    Batch::of_promise(promise).unwrap()
}

#[tokio::test]
async fn fine_grained_values_ride_on_the_next_coarse_child_and_take_no_sequence_numbers() {
    let h = Harness::new();
    let worker = h.worker(MAIN);
    worker.start("run-1", "wf", 21).await.unwrap();

    let execution = worker
        .execute(h.context("run-1").await, args(21))
        .await
        .unwrap();

    let call = h.promises.get("run-1/0").await.unwrap();
    assert_eq!(
        ChildIdentity::of(&call),
        ChildIdentity::Function("double".into())
    );
    assert!(call.is_resolved());
    assert_eq!(int(&call.value), 42);
    assert!(!h.child_exists("run-1/1").await);

    let batch = batch_of(&call);
    assert_eq!(batch.len(), 2);
    let (HostValue::Now(now), HostValue::Random(random)) =
        (&execution.trace[0], &execution.trace[1])
    else {
        panic!("unexpected trace {:?}", execution.trace);
    };
    assert_eq!(batch.entries()[0], BatchEntry::Now(EpochMillis::new(*now)));
    assert!(matches!(batch.entries()[1], BatchEntry::Random(r) if r.as_f64() == *random));
    assert!(execution.tail.is_empty());
}

#[tokio::test]
async fn replay_yields_identical_values_without_extending_the_journal() {
    let h = Harness::new();
    let worker = h.worker(MAIN);
    worker.start("run-2", "wf", 21).await.unwrap();

    let first = worker
        .execute(h.context("run-2").await, args(21))
        .await
        .unwrap();
    let second = worker
        .execute(h.context("run-2").await, args(21))
        .await
        .unwrap();

    assert_eq!(first, second);
    assert!(!h.child_exists("run-2/1").await);
}

#[tokio::test]
async fn a_guest_that_swaps_a_value_kind_inside_a_batch_diverges() {
    let h = Harness::new();
    let worker = h.worker(MAIN);
    h.unpinned_root("run-3", 21).await;
    worker
        .execute(h.context("run-3").await, args(21))
        .await
        .unwrap();

    let error = h
        .worker(RANDOM_FIRST)
        .execute(h.context("run-3").await, vec![])
        .await
        .unwrap_err();

    match error {
        ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "run-3/0#journal/0");
            assert_eq!(expected, ChildIdentity::Function(NOW_FUNCTION.into()));
            assert_eq!(found, ChildIdentity::Function(RANDOM_FUNCTION.into()));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }
}

#[tokio::test]
async fn a_guest_that_makes_the_coarse_call_after_fewer_values_diverges() {
    let h = Harness::new();
    let worker = h.worker(MAIN);
    h.unpinned_root("run-3f", 21).await;
    worker
        .execute(h.context("run-3f").await, args(21))
        .await
        .unwrap();

    let error = h
        .worker(NOW_THEN_CALL)
        .execute(h.context("run-3f").await, args(21))
        .await
        .unwrap_err();

    match error {
        ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "run-3f/0#journal/1");
            assert_eq!(expected, ChildIdentity::Function(RANDOM_FUNCTION.into()));
            assert_eq!(found, ChildIdentity::Function("double".into()));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }
}

#[tokio::test]
async fn a_guest_that_asks_for_more_values_than_the_batch_holds_diverges() {
    let h = Harness::new();
    let worker = h.worker(MAIN);
    h.unpinned_root("run-3m", 21).await;
    worker
        .execute(h.context("run-3m").await, args(21))
        .await
        .unwrap();

    let error = h
        .worker(NOW_RANDOM_NOW_THEN_CALL)
        .execute(h.context("run-3m").await, args(21))
        .await
        .unwrap_err();

    match error {
        ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "run-3m/0");
            assert_eq!(expected, ChildIdentity::Function("double".into()));
            assert_eq!(found, ChildIdentity::Function(NOW_FUNCTION.into()));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }
}

#[tokio::test]
async fn values_that_were_never_flushed_leave_no_journal_entry_and_are_regenerated() {
    let h = Harness::new();
    let crashing = h.worker(NOW_RANDOM_THEN_TRAP);
    h.unpinned_root("run-9", 21).await;

    let error = crashing
        .execute(h.context("run-9").await, args(21))
        .await
        .unwrap_err();
    assert!(matches!(error, ClientError::Terminal(_)), "{error:?}");
    assert!(!h.child_exists("run-9/0").await);

    let next = h.worker(MAIN);
    let execution = next
        .execute(h.context("run-9").await, args(21))
        .await
        .unwrap();
    let call = h.promises.get("run-9/0").await.unwrap();
    assert_eq!(batch_of(&call).len(), 2);
    assert_eq!(execution.trace.len(), 3);
}

#[tokio::test]
async fn a_batch_past_the_cap_is_flushed_as_its_own_child_and_replays() {
    let h = Harness::new();
    let limits = Limits {
        batch: BatchCap::new(2).unwrap(),
        ..Limits::default()
    };
    let worker = h.worker(THREE_NOWS_THEN_CALL).limits(limits);
    h.unpinned_root("run-10", 5).await;

    let first = worker
        .execute(h.context("run-10").await, args(5))
        .await
        .unwrap();

    let flush = h.promises.get("run-10/0").await.unwrap();
    let call = h.promises.get("run-10/1").await.unwrap();
    assert_eq!(
        ChildIdentity::of(&flush),
        ChildIdentity::Function(FLUSH_FUNCTION.into())
    );
    assert!(flush.is_resolved());
    assert_eq!(batch_of(&flush).len(), 2);
    assert!(ParamHeaders::of(&flush).get("workflow:wasm-wait").is_none());
    assert_eq!(
        ChildIdentity::of(&call),
        ChildIdentity::Function("double".into())
    );
    assert_eq!(batch_of(&call).len(), 1);

    let second = worker
        .execute(h.context("run-10").await, args(5))
        .await
        .unwrap();
    assert_eq!(first, second);
    assert!(!h.child_exists("run-10/2").await);

    let error = h
        .worker(TWO_NOWS_THEN_CALL)
        .limits(limits)
        .execute(h.context("run-10").await, args(5))
        .await
        .unwrap_err();
    match error {
        ClientError::Nondeterminism {
            child_id, expected, ..
        } => {
            assert_eq!(child_id, "run-10/0");
            assert_eq!(expected, ChildIdentity::Function(FLUSH_FUNCTION.into()));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }
}

#[tokio::test]
async fn a_suspending_sleep_carries_the_buffered_values_and_resume_replays_them() {
    let h = Harness::new();
    let worker = h.worker(NOW_THEN_SLEEP);
    worker.start("run-11", "wf", 0).await.unwrap();
    let registry = Arc::new(worker.registry("wf"));

    h.run_task(&registry, "run-11").await;
    let timer = h.promises.get("run-11/0").await.unwrap();
    assert_eq!(ChildIdentity::of(&timer), ChildIdentity::Timer);
    let batch = batch_of(&timer);
    assert_eq!(batch.len(), 1);
    let BatchEntry::Now(now) = batch.entries()[0] else {
        panic!("expected a now entry");
    };

    h.promises
        .resolve("run-11/0", Value::default())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    h.run_task(&registry, "run-11").await;

    let root = h.promises.get("run-11").await.unwrap();
    assert!(root.is_resolved());
    assert_eq!(int(&root.value), now.as_i64());
}

#[tokio::test]
async fn values_after_the_last_coarse_child_are_attached_to_the_root_outcome() {
    let h = Harness::new();
    let worker = h.worker(CALL_THEN_NOW);
    worker.start("run-12", "wf", 4).await.unwrap();
    let mut registry = worker.registry("wf");
    registry.register("double", |_, args| async move {
        let n = codec::decode::<i64>(&args[0]).unwrap().unwrap();
        codec::encode(&(n * 2))
    });

    h.run_task(&Arc::new(registry), "run-12").await;

    let root = h.promises.get("run-12").await.unwrap();
    assert!(root.is_resolved());
    let raw = root
        .value
        .headers
        .as_ref()
        .unwrap()
        .get(JOURNAL_HEADER)
        .unwrap()
        .clone();
    let tail = Batch::of_headers(&ParamHeaders::new().with(JOURNAL_HEADER, raw), "run-12").unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(
        tail.entries()[0],
        BatchEntry::Now(EpochMillis::new(int(&root.value)))
    );
    assert!(root
        .value
        .headers
        .as_ref()
        .unwrap()
        .contains_key(JOURNAL_HEADER));
    assert!(!h.child_exists("run-12/1").await);
}

#[tokio::test]
async fn version_records_the_latest_for_a_new_run_and_replays_it() {
    let h = Harness::new();
    let worker = h.worker(VERSION_ONLY);
    worker.start("run-13", "wf", 0).await.unwrap();

    let first = worker
        .execute(h.context("run-13").await, args(0))
        .await
        .unwrap();
    let second = worker
        .execute(h.context("run-13").await, args(0))
        .await
        .unwrap();

    assert_eq!(first.output, 2);
    assert_eq!(first, second);
    assert_eq!(
        first.trace,
        vec![HostValue::Version {
            change_id: "feature".into(),
            version: 2
        }]
    );
    let marker = h.promises.get("run-13/version/feature").await.unwrap();
    assert!(marker.is_resolved());
    assert_eq!(int(&marker.value), 2);
    assert!(!h.child_exists("run-13/0").await);
}

#[tokio::test]
async fn version_gives_zero_to_a_run_that_went_past_the_change_under_old_code() {
    let h = Harness::new();
    let old = h.worker(PLAIN_CALL);
    h.unpinned_root("run-14", 21).await;
    old.execute(h.context("run-14").await, args(21))
        .await
        .unwrap();

    let new = h.worker(VERSIONED_CALL);
    let execution = new
        .execute(h.context("run-14").await, args(21))
        .await
        .unwrap();

    assert_eq!(execution.output, 42);
    let marker = h.promises.get("run-14/version/feature").await.unwrap();
    assert_eq!(int(&marker.value), 0);

    let fresh = h.worker(VERSIONED_CALL);
    fresh.start("run-15", "wf", 21).await.unwrap();
    let execution = fresh
        .execute(h.context("run-15").await, args(21))
        .await
        .unwrap();
    assert_eq!(execution.output, 2042);
}

#[tokio::test]
async fn http_runs_as_a_journaled_child_and_replay_does_not_call_the_client_again() {
    let h = Harness::new();
    let client = ScriptedClient::answering(200, "hello");
    let wasm = http_guest("http://example.test/hello", true);
    let worker = h.worker(&wasm).http_client(client.clone());
    worker.start("run-16", "wf", 0).await.unwrap();

    let first = worker
        .execute(h.context_with(&worker, "run-16").await, args(0))
        .await
        .unwrap();
    assert_eq!(first.output, 200 * 1_000_000 + 5 * 1_000 + i64::from(b'h'));
    assert_eq!(client.calls(), 1);

    let child = h.promises.get("run-16/0").await.unwrap();
    assert_eq!(
        ChildIdentity::of(&child),
        ChildIdentity::Function(HTTP_FUNCTION.into())
    );
    assert!(child.is_resolved());
    assert_eq!(batch_of(&child).len(), 1);
    let request = HttpRequest {
        method: HttpMethod::new("GET"),
        url: HttpUrl::new("http://example.test/hello"),
        body: Body::default(),
    };
    assert_eq!(client.seen.lock().unwrap()[0], request);
    let sorted = serde_json::json!({"body":"", "method":"GET", "url":"http://example.test/hello"});
    let digest = ArgsDigest::of(&[codec::encode(&sorted).unwrap()]).unwrap();
    assert_eq!(ArgsDigest::stored(&child), Some(digest));
    let outcome: HttpOutcome = codec::decode(&child.value).unwrap().unwrap();
    assert!(matches!(outcome, HttpOutcome::Response(r) if r.status.get() == 200));

    let second = worker
        .execute(h.context_with(&worker, "run-16").await, args(0))
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(client.calls(), 1);
}

#[tokio::test]
async fn protected_legacy_http_replay_accepts_only_the_recorded_url_without_resending() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use durable_nats_sdk::{KeyAlias, KeyEntry, OriginProtection, PayloadCodec, PayloadProtection};
    use std::collections::BTreeMap;

    let alias = KeyAlias::parse("fixture").unwrap();
    let entry = KeyEntry::new([13; 32], [21; 32], false).unwrap();
    let ring = OriginProtection::new(alias.clone(), BTreeMap::from([(alias, entry)])).unwrap();
    let protection = PayloadProtection::single("test", ring);
    let transport = Arc::new(Transport::with_codec(
        Arc::new(LocalNetwork::new()),
        "test",
        PayloadCodec::for_origin("test", Some(&protection)).unwrap(),
    ));
    let h = Harness {
        promises: PromiseClient::new(transport.clone()),
        transport,
    };
    let client = ScriptedClient::answering(200, "hello");
    let worker = h
        .worker(&http_guest("http://example.test/a", false))
        .http_client(client.clone());
    h.promises
        .create_logical(
            CreateOptions::new("legacy", i64::MAX).tag("workflow:fn", "wf"),
            &serde_json::json!([0]),
        )
        .await
        .unwrap();

    // Let the protected SDK record the historical wire order and its keyed fingerprint.
    let legacy = Value {
        headers: None,
        data: Some(STANDARD.encode(br#"{"method":"GET","url":"http://example.test/a","body":""}"#)),
    };
    h.context_with(&worker, "legacy")
        .await
        .step(HTTP_FUNCTION, vec![legacy])
        .await
        .unwrap();
    assert_eq!(client.calls(), 1);

    let replay = worker
        .execute(h.context_with(&worker, "legacy").await, args(0))
        .await
        .unwrap();
    assert_eq!(replay.output, 200 * 1_000_000 + 5 * 1_000 + i64::from(b'h'));

    let changed = h
        .worker(&http_guest("http://example.test/b", false))
        .http_client(client.clone());
    let error = changed
        .execute(h.context_with(&changed, "legacy").await, args(0))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ClientError::Nondeterminism {
            child_id,
            expected: ChildIdentity::Arguments(_),
            found: ChildIdentity::Arguments(_),
        } if child_id == "legacy/0"
    ));
    assert_eq!(client.calls(), 1);
}

#[tokio::test]
async fn http_with_a_different_url_on_replay_diverges_by_args_digest() {
    let h = Harness::new();
    let client = ScriptedClient::answering(200, "hello");
    let worker = h
        .worker(&http_guest("http://example.test/a", false))
        .http_client(client.clone());
    h.unpinned_root("run-17", 0).await;
    worker
        .execute(h.context_with(&worker, "run-17").await, args(0))
        .await
        .unwrap();

    let other = h
        .worker(&http_guest("http://example.test/b", false))
        .http_client(client.clone());
    let error = other
        .execute(h.context_with(&other, "run-17").await, args(0))
        .await
        .unwrap_err();

    match error {
        ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "run-17/0");
            assert!(matches!(expected, ChildIdentity::Arguments(_)));
            assert!(matches!(found, ChildIdentity::Arguments(_)));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }
    assert_eq!(client.calls(), 1);
}

#[tokio::test]
async fn a_transport_failure_is_recorded_as_the_result_and_replays_identically() {
    let h = Harness::new();
    let client = ScriptedClient::failing("connection refused");
    let worker = h
        .worker(&http_guest("http://example.test/down", false))
        .http_client(client.clone());
    worker.start("run-18", "wf", 0).await.unwrap();

    let first = worker
        .execute(h.context_with(&worker, "run-18").await, args(0))
        .await
        .unwrap();
    let second = worker
        .execute(h.context_with(&worker, "run-18").await, args(0))
        .await
        .unwrap();

    assert_eq!(first.trace, vec![HostValue::Http { status: None }]);
    assert_eq!(first, second);
    assert_eq!(client.calls(), 1);
    let child = h.promises.get("run-18/0").await.unwrap();
    assert!(child.is_resolved());
    let outcome: HttpOutcome = codec::decode(&child.value).unwrap().unwrap();
    assert_eq!(
        outcome,
        HttpOutcome::Failure {
            message: HttpFailure::new("connection refused")
        }
    );
}

#[tokio::test]
async fn a_non_success_status_is_a_result_not_an_error() {
    let h = Harness::new();
    let client = ScriptedClient::answering(503, "busy");
    let worker = h
        .worker(&http_guest("http://example.test/busy", false))
        .http_client(client);
    worker.start("run-19", "wf", 0).await.unwrap();

    let execution = worker
        .execute(h.context_with(&worker, "run-19").await, args(0))
        .await
        .unwrap();

    assert_eq!(execution.trace, vec![HostValue::Http { status: Some(503) }]);
}

#[tokio::test]
async fn an_http_child_left_open_by_a_dead_attempt_is_interrupted_not_sent_again() {
    let h = Harness::new();
    let client = ScriptedClient::answering(200, "hello");
    let url = "http://example.test/charge";
    let worker = h
        .worker(&http_guest(url, false))
        .http_client(client.clone());
    worker.start("run-20", "wf", 0).await.unwrap();
    let request = HttpRequest {
        method: HttpMethod::new("GET"),
        url: HttpUrl::new(url),
        body: Body::default(),
    };
    // Simulate an old preserve_order worker even in a sorted-map build.
    use base64::{engine::general_purpose::STANDARD, Engine};
    let encoded = Value {
        headers: None,
        data: Some(STANDARD.encode(serde_json::to_vec(&request).unwrap())),
    };
    DurableEngine::new(h.transport.clone())
        .create_child_promise(
            "run-20/0",
            "run-20",
            HTTP_FUNCTION,
            codec::encode(&vec![encoded.clone()]).unwrap(),
            &ArgsDigest::of(&[encoded]).unwrap(),
            None,
        )
        .await
        .unwrap();

    let error = worker
        .execute(h.context_with(&worker, "run-20").await, args(0))
        .await
        .unwrap_err();

    assert!(
        matches!(error, ClientError::Interrupted { .. }),
        "{error:?}"
    );
    assert_eq!(client.calls(), 0);
}

#[tokio::test]
async fn the_default_client_performs_a_real_request_against_a_local_listener() {
    let h = Harness::new();
    let (url, hits) = serve_hello().await;
    let authority = url.trim_start_matches("http://").trim_end_matches("/hello");
    let worker = h
        .worker(&http_guest(&url, false))
        .http_policy(HttpPolicy::default().allow(local_rule(authority)));
    worker.start("run-21", "wf", 0).await.unwrap();

    let first = worker
        .execute(h.context_with(&worker, "run-21").await, args(0))
        .await
        .unwrap();
    let second = worker
        .execute(h.context_with(&worker, "run-21").await, args(0))
        .await
        .unwrap();

    assert_eq!(first.output, 200 * 1_000_000 + 5 * 1_000 + i64::from(b'h'));
    assert_eq!(first, second);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn try_call_hands_a_child_failure_to_the_guest_and_replays_the_same_message() {
    let h = Harness::new();
    let worker = h.worker(&try_call_guest("fail"));
    worker.start("run-22", "wf", 7).await.unwrap();

    let first = worker
        .execute(h.context("run-22").await, args(7))
        .await
        .unwrap();
    let second = worker
        .execute(h.context("run-22").await, args(7))
        .await
        .unwrap();

    let child = h.promises.get("run-22/0").await.unwrap();
    assert!(child.is_settled() && !child.is_resolved());
    let stored = child.value.data.clone().unwrap();
    assert_eq!(first.output, -(stored.len() as i64));
    assert_eq!(
        first.trace,
        vec![HostValue::TryCall {
            function: "fail".into(),
            result: Err(stored)
        }]
    );
    assert_eq!(first, second);
}

#[tokio::test]
async fn try_call_returns_the_value_through_the_out_pointer_on_success() {
    let h = Harness::new();
    let worker = h.worker(&try_call_guest("double"));
    worker.start("run-23", "wf", 21).await.unwrap();

    let execution = worker
        .execute(h.context("run-23").await, args(21))
        .await
        .unwrap();

    assert_eq!(execution.output, 42);
    assert_eq!(
        execution.trace,
        vec![HostValue::TryCall {
            function: "double".into(),
            result: Ok(42)
        }]
    );
}

#[tokio::test]
async fn try_call_does_not_hide_a_suspension_from_the_worker() {
    let h = Harness::new();
    let worker = h.worker(&try_call_guest("remote"));
    worker.start("run-24", "wf", 1).await.unwrap();

    let registry = Arc::new(worker.registry("wf"));

    h.run_task(&registry, "run-24").await;

    assert!(h.promises.get("run-24").await.unwrap().is_pending());
    let child = h.promises.get("run-24/0").await.unwrap();
    assert_eq!(
        ChildIdentity::of(&child),
        ChildIdentity::Function("remote".into())
    );
    assert!(child.is_pending());
}

#[tokio::test]
async fn fuel_exhaustion_rejects_the_run_without_retrying_and_keeps_the_journal() {
    let h = Harness::new();
    let limits = Limits {
        fuel: Fuel::new(50_000),
        ..Limits::default()
    };
    let worker = h.worker(CALL_THEN_SPIN).limits(limits);
    worker.start("run-25", "wf", 3).await.unwrap();
    let mut registry = worker.registry("wf");
    registry.register("double", |_, args| async move {
        let n = codec::decode::<i64>(&args[0]).unwrap().unwrap();
        codec::encode(&(n * 2))
    });

    h.run_task(&Arc::new(registry), "run-25").await;

    let root = h.promises.get("run-25").await.unwrap();
    assert!(root.is_settled() && !root.is_resolved());
    assert!(root.value.data.unwrap().contains("fuel budget of 50000"));
    assert!(h.promises.get("run-25/0").await.unwrap().is_resolved());
}

#[tokio::test]
async fn fuel_exhaustion_surfaces_as_a_terminal_error() {
    let h = Harness::new();
    let worker = h.worker(SPIN).limits(Limits {
        fuel: Fuel::new(10_000),
        ..Limits::default()
    });
    worker.start("run-26", "wf", 0).await.unwrap();

    let error = worker
        .execute(h.context("run-26").await, args(0))
        .await
        .unwrap_err();

    assert!(
        matches!(&error, ClientError::Terminal(m) if m.contains("fuel")),
        "{error:?}"
    );
}

#[tokio::test]
async fn fuel_used_is_the_same_on_live_and_replayed_attempts() {
    let h = Harness::new();
    let worker = h.worker(MAIN);
    worker.start("run-27", "wf", 21).await.unwrap();

    let first = worker
        .execute(h.context("run-27").await, args(21))
        .await
        .unwrap();
    let second = worker
        .execute(h.context("run-27").await, args(21))
        .await
        .unwrap();

    assert!(first.fuel_used > Fuel::new(0));
    assert_eq!(first.fuel_used, second.fuel_used);
}

#[tokio::test]
async fn growing_memory_past_the_cap_is_a_terminal_error() {
    let h = Harness::new();
    let worker = h.worker(GROW_FOREVER).limits(Limits {
        memory: MemoryCap::pages(4),
        ..Limits::default()
    });
    worker.start("run-28", "wf", 0).await.unwrap();

    let error = worker
        .execute(h.context("run-28").await, args(0))
        .await
        .unwrap_err();

    assert!(
        matches!(&error, ClientError::Terminal(m) if m.contains("memory cap")),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_module_whose_initial_memory_exceeds_the_cap_never_starts() {
    let h = Harness::new();
    let worker = h.worker(BIG_INITIAL_MEMORY).limits(Limits {
        memory: MemoryCap::pages(1),
        ..Limits::default()
    });
    worker.start("run-29", "wf", 0).await.unwrap();

    let error = worker
        .execute(h.context("run-29").await, args(0))
        .await
        .unwrap_err();

    assert!(
        matches!(&error, ClientError::Terminal(m) if m.contains("memory cap")),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_guest_trap_is_terminal() {
    let h = Harness::new();
    let worker = h.worker(TRAP);
    worker.start("run-30", "wf", 0).await.unwrap();

    let error = worker
        .execute(h.context("run-30").await, args(0))
        .await
        .unwrap_err();

    assert!(
        matches!(&error, ClientError::Terminal(m) if m.contains("trapped")),
        "{error:?}"
    );
}

#[tokio::test]
async fn compiled_modules_are_cached_by_hash() {
    let h = Harness::new();
    let cache = ModuleCache::new().unwrap();
    let main = wat::parse_str(MAIN).unwrap();
    let other = wat::parse_str(RANDOM_FIRST).unwrap();

    let a = WasmWorker::with_cache(&main, h.transport.clone(), &cache).unwrap();
    let b = WasmWorker::with_cache(&main, h.transport.clone(), &cache).unwrap();
    assert_eq!(a.module_hash(), b.module_hash());
    assert_eq!(cache.compilations(), 1);
    assert_eq!(cache.len(), 1);

    WasmWorker::with_cache(&other, h.transport.clone(), &cache).unwrap();
    assert_eq!(cache.compilations(), 2);
    assert_eq!(cache.len(), 2);

    a.start("run-31", "wf", 21).await.unwrap();
    let execution = b
        .execute(h.context("run-31").await, args(21))
        .await
        .unwrap();
    assert_eq!(execution.trace.len(), 3);
}

#[tokio::test]
async fn unknown_imports_fail_instantiation_before_any_journal_write() {
    let h = Harness::new();
    let worker = h.worker(AMBIENT_CLOCK);
    worker.start("run-4", "wf", 0).await.unwrap();

    let error = worker
        .execute(h.context("run-4").await, vec![])
        .await
        .unwrap_err();

    assert!(
        error.to_string().contains("cannot be instantiated"),
        "{error}"
    );
    assert!(!h.child_exists("run-4/0").await);
}

#[tokio::test]
async fn root_is_pinned_to_the_module_hash() {
    let h = Harness::new();
    let worker = h.worker(MAIN);
    worker.start("run-5", "wf", 1).await.unwrap();

    let root = h.promises.get("run-5").await.unwrap();
    assert_eq!(
        root.tags.get("workflow:wasm-journal").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        root.tags.get(MODULE_TAG).map(String::as_str),
        Some(worker.module_hash().as_str())
    );
    assert_eq!(
        *worker.module_hash(),
        ModuleHash::of(&wat::parse_str(MAIN).unwrap())
    );
}

#[tokio::test]
async fn a_different_module_is_refused_and_leaves_the_journal_untouched() {
    let h = Harness::new();
    let pinned = h.worker(MAIN);
    pinned.start("run-6", "wf", 21).await.unwrap();

    let patched = h.worker(RANDOM_FIRST);
    let error = patched
        .execute(h.context("run-6").await, args(21))
        .await
        .unwrap_err();

    assert!(matches!(error, ClientError::Transient(_)), "{error:?}");
    assert!(error.to_string().contains(pinned.module_hash().as_str()));
    assert!(!h.child_exists("run-6/0").await);
}

#[tokio::test]
async fn sleep_suspends_the_task_and_resume_replays_recorded_values() {
    let h = Harness::new();
    let worker = h.worker(MAIN_WITH_SLEEP);
    worker.start("run-7", "wf", 21).await.unwrap();
    let mut registry = worker.registry("wf");
    registry.register("double", |_, args| async move {
        let n = codec::decode::<i64>(&args[0]).unwrap().unwrap();
        codec::encode(&(n * 2))
    });
    let registry = Arc::new(registry);

    h.run_task(&registry, "run-7").await;
    assert!(h.promises.get("run-7").await.unwrap().is_pending());
    let timer = h.promises.get("run-7/1").await.unwrap();
    assert_eq!(ChildIdentity::of(&timer), ChildIdentity::Timer);

    h.promises
        .resolve("run-7/1", Value::default())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    h.run_task(&registry, "run-7").await;

    let call = h.promises.get("run-7/0").await.unwrap();
    let batch = batch_of(&call);
    let (BatchEntry::Now(now), BatchEntry::Random(random)) =
        (batch.entries()[0], batch.entries()[1])
    else {
        panic!("unexpected batch {batch:?}");
    };
    let root = h.promises.get("run-7").await.unwrap();
    assert!(root.is_resolved());
    assert_eq!(
        int(&root.value),
        now.as_i64() + 42 + (random.as_f64() * 1000.0) as i64
    );
}

#[tokio::test]
async fn guest_call_records_the_args_digest_and_a_different_argument_diverges() {
    let h = Harness::new();
    let worker = h.worker(MAIN);
    worker.start("run-8", "wf", 21).await.unwrap();
    worker
        .execute(h.context("run-8").await, args(21))
        .await
        .unwrap();

    let call = h.promises.get("run-8/0").await.unwrap();
    let digest = ArgsDigest::of(&[codec::encode(&21i64).unwrap()]).unwrap();
    assert_eq!(
        call.tags.get("workflow:args").map(String::as_str),
        Some(digest.as_str())
    );
    assert_eq!(ArgsDigest::stored(&call), Some(digest.clone()));

    let error = worker
        .execute(h.context("run-8").await, args(30))
        .await
        .unwrap_err();
    match error {
        ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        } => {
            let other = ArgsDigest::of(&[codec::encode(&30i64).unwrap()]).unwrap();
            assert_eq!(child_id, "run-8/0");
            assert_eq!(expected, ChildIdentity::Arguments(digest));
            assert_eq!(found, ChildIdentity::Arguments(other));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }
}

#[tokio::test]
async fn a_denied_host_is_journaled_as_a_result_the_guest_can_see_and_replays_unchanged() {
    let h = Harness::new();
    let (url, hits) = serve_hello().await;
    let worker = h.worker(&http_guest(&url, false));
    worker.start("run-30", "wf", 0).await.unwrap();

    let first = worker
        .execute(h.context_with(&worker, "run-30").await, args(0))
        .await
        .unwrap();
    assert_eq!(first.trace, vec![HostValue::Http { status: None }]);
    let child = h.promises.get("run-30/0").await.unwrap();
    assert!(child.is_resolved());
    let outcome: HttpOutcome = codec::decode(&child.value).unwrap().unwrap();
    assert_eq!(
        outcome,
        HttpOutcome::Denied {
            reason: HttpDenial::HostNotAllowed
        }
    );

    let second = worker
        .execute(h.context_with(&worker, "run-30").await, args(0))
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn loosening_the_policy_after_a_denial_still_replays_the_stored_denial() {
    let h = Harness::new();
    let (url, hits) = serve_hello().await;
    let authority = url.trim_start_matches("http://").trim_end_matches("/hello");
    let strict = h.worker(&http_guest(&url, false));
    strict.start("run-31", "wf", 0).await.unwrap();
    let first = strict
        .execute(h.context_with(&strict, "run-31").await, args(0))
        .await
        .unwrap();

    let loose = strict
        .clone()
        .http_policy(HttpPolicy::default().allow(local_rule(authority)));
    let second = loose
        .execute(h.context_with(&loose, "run-31").await, args(0))
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn tightening_the_policy_after_a_response_still_replays_the_stored_response() {
    let h = Harness::new();
    let (url, hits) = serve_hello().await;
    let authority = url.trim_start_matches("http://").trim_end_matches("/hello");
    let loose = h
        .worker(&http_guest(&url, false))
        .http_policy(HttpPolicy::default().allow(local_rule(authority)));
    loose.start("run-32", "wf", 0).await.unwrap();
    let first = loose
        .execute(h.context_with(&loose, "run-32").await, args(0))
        .await
        .unwrap();
    assert_eq!(first.output, 200 * 1_000_000 + 5 * 1_000 + i64::from(b'h'));

    let strict = loose.clone().http_policy(HttpPolicy::default());
    let second = strict
        .execute(h.context_with(&strict, "run-32").await, args(0))
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_oversize_response_is_journaled_as_a_denial_and_replays() {
    let h = Harness::new();
    let (url, hits) = serve_hello().await;
    let authority = url.trim_start_matches("http://").trim_end_matches("/hello");
    let worker = h.worker(&http_guest(&url, false)).http_policy(
        HttpPolicy::default()
            .allow(local_rule(authority))
            .response_cap(ByteLimit::new(4)),
    );
    worker.start("run-33", "wf", 0).await.unwrap();
    let first = worker
        .execute(h.context_with(&worker, "run-33").await, args(0))
        .await
        .unwrap();
    let child = h.promises.get("run-33/0").await.unwrap();
    let outcome: HttpOutcome = codec::decode(&child.value).unwrap().unwrap();
    assert_eq!(
        outcome,
        HttpOutcome::Denied {
            reason: HttpDenial::ResponseTooLarge
        }
    );
    let second = worker
        .execute(h.context_with(&worker, "run-33").await, args(0))
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_oversize_request_body_is_terminal_and_writes_no_child() {
    let h = Harness::new();
    let client = ScriptedClient::answering(200, "hello");
    let wat = http_guest("http://example.test/a", false).replace(
        "(i32.const 0) (i32.const 0)))",
        "(i32.const 0) (i32.const 16)))",
    );
    let worker = h
        .worker(&wat)
        .http_client(client.clone())
        .http_policy(HttpPolicy::default().request_cap(ByteLimit::new(8)))
        .http_client(client.clone());
    worker.start("run-34", "wf", 0).await.unwrap();

    let error = worker
        .execute(h.context_with(&worker, "run-34").await, args(0))
        .await
        .unwrap_err();

    assert!(matches!(error, ClientError::Terminal(_)), "{error:?}");
    assert_eq!(client.calls(), 0);
    assert!(h.promises.get("run-34/0").await.is_err());
}
