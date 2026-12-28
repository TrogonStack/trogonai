mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use common::guests::{
    await_missing_guest, cancellation_status_guest, detach_then_await_guest, detached_guest,
    external_guest, module, rpc_guest, timed_external_guest,
};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{
    ArgsDigest, ChildIdSequencer, ChildIdentity, DurableEngine, EffectsCache,
};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::recorded::{EpochMillis, FLUSH_FUNCTION};
use durable_nats_sdk::wire::{DurablePromise, Value};
use durable_nats_sdk::worker::{process_task, Registry};
use durable_nats_wasm_worker::{
    Batch, BatchEntry, ByteLimit, Capture, FunctionName, HostValue, HttpPolicy, JsonArgs, Outcome,
    PromiseId, WasmWorker,
};
use serde_json::json;

struct Harness {
    transport: Arc<Transport>,
    promises: PromiseClient,
    doubled: Arc<AtomicUsize>,
}

impl Harness {
    fn new() -> Self {
        let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
        Self {
            promises: PromiseClient::new(transport.clone()),
            transport,
            doubled: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn worker(&self, wat: &str) -> WasmWorker {
        let wasm = wat::parse_str(wat).expect("valid wat");
        WasmWorker::new(&wasm, self.transport.clone()).expect("compile")
    }

    fn registry(&self) -> Registry {
        let mut registry = Registry::new();
        self.add_functions(&mut registry);
        registry
    }

    fn add_functions(&self, registry: &mut Registry) {
        let doubled = self.doubled.clone();
        registry.register("double", move |_, args| {
            let doubled = doubled.clone();
            async move {
                doubled.fetch_add(1, Ordering::SeqCst);
                let n = codec::decode::<i64>(&args[0]).unwrap().unwrap();
                codec::encode(&(n * 2))
            }
        });
        registry.register("fail", |_, _| async {
            Err::<Value, _>(ClientError::Rejected("nope".into()))
        });
    }

    async fn context(&self, run_id: &str) -> Context {
        let cache = Arc::new(EffectsCache::new());
        DurableEngine::new(self.transport.clone())
            .load_cache(run_id, &cache)
            .await
            .expect("load journal");
        Context::new(
            run_id,
            0,
            0,
            cache,
            Arc::new(ChildIdSequencer::new()),
            Arc::new(self.registry()),
            self.transport.clone(),
            Arc::new(DependencyMap::new()),
        )
    }

    async fn unpinned_root(&self, run_id: &str) {
        self.promises
            .create(
                CreateOptions::new(run_id, i64::MAX)
                    .param(codec::encode(&vec![0i64]).unwrap())
                    .tag("workflow:fn", "wf")
                    .tag("workflow:target", "nats://workers.wasm")
                    .tag("workflow:wasm-journal", "1"),
            )
            .await
            .unwrap();
    }

    async fn start(&self, worker: &WasmWorker, run_id: &str) -> Arc<Registry> {
        worker.start(run_id, "wf", 0).await.unwrap();
        let mut registry = worker.registry("wf");
        self.add_functions(&mut registry);
        Arc::new(registry)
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

    async fn resume(&self, registry: &Arc<Registry>, id: &str) {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        self.run_task(registry, id).await;
    }

    async fn root(&self, id: &str) -> DurablePromise {
        self.promises.get(id).await.unwrap()
    }

    async fn exists(&self, id: &str) -> bool {
        self.promises.get(id).await.is_ok()
    }
}

fn assert_wait(marker: &DurablePromise, kind: &str, target: &str, sequence: u32) {
    assert!(marker.is_resolved());
    assert_eq!(
        ChildIdentity::of(marker),
        ChildIdentity::Function(FLUSH_FUNCTION.into())
    );
    let raw = &marker.param.headers.as_ref().unwrap()["workflow:wasm-wait"];
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(raw).unwrap(),
        json!({"kind": kind, "target": target, "sequence": sequence})
    );
}

fn int(value: &Value) -> i64 {
    codec::decode::<i64>(value).unwrap().unwrap()
}

fn digest_of(args: &[serde_json::Value]) -> ArgsDigest {
    let encoded: Vec<Value> = args.iter().map(|a| codec::encode(a).unwrap()).collect();
    ArgsDigest::of(&encoded).unwrap()
}

fn rpc_ok(function: &str, text: &str) -> HostValue {
    HostValue::Rpc {
        function: FunctionName::new(function),
        outcome: Ok(text.to_owned()),
    }
}

#[tokio::test]
async fn rpc_journals_a_child_with_identity_and_args_digest_and_replay_does_not_rerun_it() {
    let h = Harness::new();
    let worker = h.worker(&rpc_guest("double", "[21]", false));
    worker.start("rpc-1", "wf", 0).await.unwrap();

    let first = worker
        .execute(h.context("rpc-1").await, vec![])
        .await
        .unwrap();
    let second = worker
        .execute(h.context("rpc-1").await, vec![])
        .await
        .unwrap();

    assert_eq!(first.trace, vec![rpc_ok("double", "42")]);
    assert_eq!(first.output, 2);
    assert_eq!(first, second);
    assert_eq!(h.doubled.load(Ordering::SeqCst), 1);

    let child = h.promises.get("rpc-1/0").await.unwrap();
    assert_eq!(
        ChildIdentity::of(&child),
        ChildIdentity::Function("double".into())
    );
    assert_eq!(ArgsDigest::stored(&child), Some(digest_of(&[json!(21)])));
    assert_eq!(int(&child.value), 42);
    assert!(!h.exists("rpc-1/1").await);
}

#[tokio::test]
async fn rpc_with_a_changed_function_or_args_diverges_on_replay() {
    let h = Harness::new();
    let worker = h.worker(&rpc_guest("double", "[21]", false));
    h.unpinned_root("rpc-2").await;
    worker
        .execute(h.context("rpc-2").await, vec![])
        .await
        .unwrap();

    let other_fn = h.worker(&rpc_guest("fail", "[21]", false));
    match other_fn
        .execute(h.context("rpc-2").await, vec![])
        .await
        .unwrap_err()
    {
        ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "rpc-2/0");
            assert_eq!(expected, ChildIdentity::Function("double".into()));
            assert_eq!(found, ChildIdentity::Function("fail".into()));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }

    let other_args = h.worker(&rpc_guest("double", "[30]", false));
    match other_args
        .execute(h.context("rpc-2").await, vec![])
        .await
        .unwrap_err()
    {
        ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "rpc-2/0");
            assert_eq!(expected, ChildIdentity::Arguments(digest_of(&[json!(21)])));
            assert_eq!(found, ChildIdentity::Arguments(digest_of(&[json!(30)])));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }
    assert_eq!(h.doubled.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_rejected_rpc_is_data_for_the_guest_and_replays_identically() {
    let h = Harness::new();
    let worker = h.worker(&rpc_guest("fail", "[]", false));
    worker.start("rpc-3", "wf", 0).await.unwrap();

    let first = worker
        .execute(h.context("rpc-3").await, vec![])
        .await
        .unwrap();
    let second = worker
        .execute(h.context("rpc-3").await, vec![])
        .await
        .unwrap();

    let stored = h.promises.get("rpc-3/0").await.unwrap().value.data.unwrap();
    assert_eq!(first.output, -(stored.len() as i64));
    assert_eq!(
        first.trace,
        vec![HostValue::Rpc {
            function: FunctionName::new("fail"),
            outcome: Err(stored)
        }]
    );
    assert_eq!(first, second);
}

#[tokio::test]
async fn a_remote_rpc_suspends_and_a_settled_child_resumes_the_run() {
    let h = Harness::new();
    let worker = h.worker(&rpc_guest("remote", "[1,\"a\"]", false));
    let registry = h.start(&worker, "rpc-4").await;

    h.run_task(&registry, "rpc-4").await;
    assert!(h.root("rpc-4").await.is_pending());
    let child = h.promises.get("rpc-4/0").await.unwrap();
    assert!(child.is_pending());
    assert_eq!(
        ChildIdentity::of(&child),
        ChildIdentity::Function("remote".into())
    );

    h.promises
        .resolve("rpc-4/0", codec::encode(&json!({"ok": [1, 2]})).unwrap())
        .await
        .unwrap();
    h.resume(&registry, "rpc-4").await;

    let root = h.root("rpc-4").await;
    assert!(root.is_resolved());
    assert_eq!(int(&root.value), r#"{"ok":[1,2]}"#.len() as i64);
}

#[tokio::test]
async fn a_remote_child_rejected_with_a_codec_value_reaches_the_guest_as_json() {
    let h = Harness::new();
    let worker = h.worker(&rpc_guest("remote", "[]", false));
    let registry = h.start(&worker, "rpc-5").await;

    h.run_task(&registry, "rpc-5").await;
    h.promises
        .reject("rpc-5/0", codec::encode(&"denied").unwrap())
        .await
        .unwrap();
    h.resume(&registry, "rpc-5").await;

    let root = h.root("rpc-5").await;
    assert!(root.is_resolved());
    assert_eq!(int(&root.value), -("\"denied\"".len() as i64));
}

#[tokio::test]
async fn rpc_args_that_are_not_a_json_array_end_the_attempt_before_any_child() {
    let h = Harness::new();
    let worker = h.worker(&rpc_guest("double", "{\"a\":1}", false));
    worker.start("rpc-6", "wf", 0).await.unwrap();

    let error = worker
        .execute(h.context("rpc-6").await, vec![])
        .await
        .unwrap_err();

    assert!(matches!(error, ClientError::Terminal(_)), "{error:?}");
    assert!(!h.exists("rpc-6/0").await);
}

#[tokio::test]
async fn recorded_request_limit_rejects_child_arguments_before_any_effect() {
    let h = Harness::new();
    let guest = rpc_guest("double", "[12345678901]", false);
    let worker = h
        .worker(&guest)
        .http_policy(HttpPolicy::default().request_cap(ByteLimit::new(12)));
    let registry = h.start(&worker, "small").await;
    h.run_task(&registry, "small").await;
    let root = h.root("small").await;
    assert!(root.is_rejected());
    assert!(
        root.value
            .data
            .as_ref()
            .unwrap()
            .contains("over the cap of 12"),
        "{root:?}"
    );
    assert!(!h.exists("small/0").await);
    let data = json!({
        "version":1, "origin":"test", "revision":1,
        "root":root, "children":[], "references":[]
    });
    let capture = Capture::parse(&serde_json::to_vec(&data).unwrap()).unwrap();
    let report = capture.replay(&wat::parse_str(&guest).unwrap(), None).await;
    assert_eq!(
        report.original.outcome,
        Outcome::ReproducedFailure,
        "{report}"
    );
    assert_eq!(report.original.denied_writes, 0);
    assert_eq!(h.doubled.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn oversize_rpc_args_are_terminal_and_write_no_child() {
    let h = Harness::new();
    let big = format!("[\"{}\"]", "x".repeat(300 * 1024));
    let worker = h.worker(&rpc_guest("double", &big, false));
    worker.start("rpc-7", "wf", 0).await.unwrap();

    let error = worker
        .execute(h.context("rpc-7").await, vec![])
        .await
        .unwrap_err();

    assert!(matches!(error, ClientError::Terminal(_)), "{error:?}");
    assert!(!h.exists("rpc-7/0").await);
}

#[tokio::test]
async fn detached_starts_a_child_without_waiting_and_hands_back_its_id() {
    let h = Harness::new();
    let worker = h.worker(&detached_guest("double", "[4]"));
    let registry = h.start(&worker, "det-1").await;

    h.run_task(&registry, "det-1").await;

    let root = h.root("det-1").await;
    assert!(root.is_resolved());
    assert_eq!(int(&root.value), "det-1/0".len() as i64);
    let child = h.promises.get("det-1/0").await.unwrap();
    assert!(root.tags.contains_key("workflow:module"));
    assert!(!child.tags.contains_key("workflow:module"));
    assert_eq!(child.tags["workflow:target"], root.tags["workflow:target"]);
    assert!(child.is_pending());
    assert_eq!(
        ChildIdentity::of(&child),
        ChildIdentity::Function("double".into())
    );
    assert_eq!(ArgsDigest::stored(&child), Some(digest_of(&[json!(4)])));
    assert_eq!(h.doubled.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn detached_replays_the_handle_without_a_second_child_and_diverges_on_change() {
    let h = Harness::new();
    let worker = h.worker(&detached_guest("double", "[4]"));
    h.unpinned_root("det-2").await;

    let first = worker
        .execute(h.context("det-2").await, vec![])
        .await
        .unwrap();
    let second = worker
        .execute(h.context("det-2").await, vec![])
        .await
        .unwrap();

    assert_eq!(
        first.trace,
        vec![HostValue::Detached {
            function: FunctionName::new("double"),
            handle: PromiseId::new("det-2/0")
        }]
    );
    assert_eq!(first, second);
    assert!(!h.exists("det-2/1").await);

    let other_fn = h.worker(&detached_guest("fail", "[4]"));
    assert!(matches!(
        other_fn.execute(h.context("det-2").await, vec![]).await.unwrap_err(),
        ClientError::Nondeterminism { expected: ChildIdentity::Function(ref e), found: ChildIdentity::Function(ref f), .. }
            if e == "double" && f == "fail"
    ));
    let other_args = h.worker(&detached_guest("double", "[5]"));
    assert!(matches!(
        other_args
            .execute(h.context("det-2").await, vec![])
            .await
            .unwrap_err(),
        ClientError::Nondeterminism {
            expected: ChildIdentity::Arguments(_),
            found: ChildIdentity::Arguments(_),
            ..
        }
    ));
}

#[tokio::test]
async fn awaiting_a_detached_handle_suspends_until_the_child_settles() {
    let h = Harness::new();
    let worker = h.worker(&detach_then_await_guest("double", "[4]"));
    let registry = h.start(&worker, "det-3").await;

    h.run_task(&registry, "det-3").await;
    assert!(h.root("det-3").await.is_pending());
    let marker = h.root("det-3/1").await;
    assert_wait(&marker, "await_child", "det-3/0", 1);
    assert!(Batch::of_promise(&marker).unwrap().is_empty());

    h.promises
        .resolve("det-3/0", codec::encode(&8i64).unwrap())
        .await
        .unwrap();
    h.resume(&registry, "det-3").await;

    let root = h.root("det-3").await;
    assert!(root.is_resolved());
    assert_eq!(int(&root.value), 1);
    assert_eq!(h.root("det-3/1").await.param.headers, marker.param.headers);
    assert!(!h.exists("det-3/2").await);
}

#[tokio::test]
async fn a_rejected_detached_handle_is_data_and_replays_identically() {
    let h = Harness::new();
    let worker = h.worker(&detach_then_await_guest("double", "[4]"));
    let registry = h.start(&worker, "det-4").await;
    h.run_task(&registry, "det-4").await;
    h.promises
        .reject("det-4/0", codec::encode(&json!({"why": "no"})).unwrap())
        .await
        .unwrap();

    let first = worker
        .execute(h.context("det-4").await, vec![])
        .await
        .unwrap();
    let second = worker
        .execute(h.context("det-4").await, vec![])
        .await
        .unwrap();

    assert_eq!(first.output, -(r#"{"why":"no"}"#.len() as i64));
    assert_eq!(
        first.trace.last(),
        Some(&HostValue::Awaited {
            handle: PromiseId::new("det-4/0"),
            outcome: Err(r#"{"why":"no"}"#.to_owned())
        })
    );
    assert_eq!(first, second);
}

#[tokio::test]
async fn awaiting_a_handle_that_does_not_exist_is_terminal() {
    let h = Harness::new();
    let worker = h.worker(&await_missing_guest("nowhere/0"));
    worker.start("det-5", "wf", 0).await.unwrap();

    let error = worker
        .execute(h.context("det-5").await, vec![])
        .await
        .unwrap_err();

    assert!(matches!(error, ClientError::Terminal(_)), "{error:?}");
    assert!(!h.exists("nowhere/0").await);
}

#[tokio::test]
async fn an_external_promise_suspends_the_run_and_resolving_it_resumes() {
    let h = Harness::new();
    let worker = h.worker(&external_guest("approval-1", false));
    let registry = h.start(&worker, "ext-1").await;

    h.run_task(&registry, "ext-1").await;
    assert!(h.root("ext-1").await.is_pending());
    let promise = h.promises.get("approval-1").await.unwrap();
    assert!(promise.is_pending());
    assert_eq!(
        promise.tags.get("workflow:external").map(String::as_str),
        Some("true")
    );
    let marker = h.root("ext-1/0").await;
    assert_wait(&marker, "external", "approval-1", 0);
    assert!(Batch::of_promise(&marker).unwrap().is_empty());

    h.promises
        .resolve("approval-1", codec::encode(&json!({"ok": true})).unwrap())
        .await
        .unwrap();
    h.resume(&registry, "ext-1").await;

    assert_eq!(h.root("ext-1/0").await.param.headers, marker.param.headers);
    assert!(!h.exists("ext-1/1").await);
    let root = h.root("ext-1").await;
    assert!(root.is_resolved());
    assert_eq!(int(&root.value), r#"{"ok":true}"#.len() as i64);

    let replay = worker
        .execute(h.context("ext-1").await, vec![])
        .await
        .unwrap();
    assert_eq!(
        replay.trace,
        vec![HostValue::External {
            id: PromiseId::new("approval-1"),
            outcome: Ok(r#"{"ok":true}"#.to_owned())
        }]
    );
}

#[tokio::test]
async fn an_external_promise_settled_before_the_run_reaches_it_does_not_suspend() {
    let h = Harness::new();
    h.promises
        .create(CreateOptions::new("approval-2", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    h.promises
        .resolve("approval-2", codec::encode(&7i64).unwrap())
        .await
        .unwrap();
    let worker = h.worker(&external_guest("approval-2", false));
    worker.start("ext-2", "wf", 0).await.unwrap();

    let execution = worker
        .execute(h.context("ext-2").await, vec![])
        .await
        .unwrap();

    assert_eq!(execution.output, 1);
}

#[tokio::test]
async fn timed_wait_replays_the_clock_used_for_its_deadline_after_replacement() {
    let h = Harness::new();
    let guest = module(
        "approval",
        "",
        "(call $finish (call $timed_wait_until (i32.const 0) (i32.const 8)
            (i64.add (call $now) (i64.const 60000))))",
    );
    let worker = h.worker(&guest);
    let registry = h.start(&worker, "timed-clock").await;
    h.run_task(&registry, "timed-clock").await;
    assert!(h.root("timed-clock").await.is_pending());
    let flush = h.root("timed-clock/0").await;
    let batch = Batch::of_promise(&flush).unwrap();
    let [BatchEntry::Now(now)] = batch.entries() else {
        panic!("the clock must be recorded before the race");
    };

    h.promises
        .resolve("approval", codec::encode(&22i64).unwrap())
        .await
        .unwrap();
    let replacement = h.worker(&guest);
    h.resume(&Arc::new(replacement.registry("wf")), "timed-clock")
        .await;
    let root = h.root("timed-clock").await;
    assert!(root.is_resolved(), "{root:?}");
    assert_eq!(int(&root.value), 2);
    let replay = replacement
        .execute(h.context("timed-clock").await, vec![])
        .await
        .unwrap();
    assert_eq!(
        replay.trace,
        vec![
            HostValue::Now(now.as_i64()),
            HostValue::TimedWaitUntil {
                id: PromiseId::new("approval"),
                deadline: now.as_i64() + 60_000,
                outcome: Ok("22".into()),
            }
        ]
    );
}

#[tokio::test]
async fn timed_wait_reply_wins_and_replays_after_worker_replacement() {
    let h = Harness::new();
    h.promises
        .create(CreateOptions::new("timed-reply", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    h.promises
        .resolve("timed-reply", codec::encode(&22i64).unwrap())
        .await
        .unwrap();
    let deadline = EpochMillis::now().as_i64().saturating_add(60_000);
    let guest = timed_external_guest("timed-reply", deadline);
    let worker = h.worker(&guest);
    worker.start("timed-reply-run", "wf", 0).await.unwrap();

    let registry = h.start(&worker, "timed-reply-run").await;
    h.run_task(&registry, "timed-reply-run").await;
    let root = h.root("timed-reply-run").await;
    assert!(root.is_resolved(), "{root:?}");
    assert_eq!(int(&root.value), 2);

    let replacement = h.worker(&guest);
    let execution = replacement
        .execute(h.context("timed-reply-run").await, vec![])
        .await
        .unwrap();
    assert_eq!(execution.output, 2);
    assert_eq!(
        execution.trace,
        vec![HostValue::TimedWaitUntil {
            id: PromiseId::new("timed-reply"),
            deadline,
            outcome: Ok("22".into()),
        }]
    );
}

#[tokio::test]
async fn timed_wait_deadline_wins_and_a_late_reply_cannot_reopen_the_run() {
    let h = Harness::new();
    let deadline = EpochMillis::now().as_i64().saturating_sub(1);
    let guest = timed_external_guest("timed-deadline", deadline);
    let worker = h.worker(&guest);
    let registry = h.start(&worker, "timed-deadline-run").await;
    h.run_task(&registry, "timed-deadline-run").await;

    let root = h.root("timed-deadline-run").await;
    assert!(root.is_resolved(), "{root:?}");
    assert!(int(&root.value) < 0);
    h.promises
        .resolve("timed-deadline", codec::encode(&99i64).unwrap())
        .await
        .unwrap();
    let unchanged = h.root("timed-deadline-run").await;
    assert_eq!(unchanged.state, root.state);
    assert_eq!(unchanged.value.data, root.value.data);
    assert_eq!(unchanged.value.headers, root.value.headers);

    let replacement = h.worker(&guest);
    let execution = replacement
        .execute(h.context("timed-deadline-run").await, vec![])
        .await
        .unwrap();
    assert_eq!(execution.output, int(&root.value));
    assert!(matches!(
        execution.trace.as_slice(),
        [HostValue::TimedWaitUntil {
            id,
            deadline: recorded,
            outcome: Err(message),
        }] if id.as_str() == "timed-deadline"
            && *recorded == deadline
            && message.starts_with("promise ")
            && message.ends_with(" timed out")
    ));
}

#[tokio::test]
async fn timed_wait_cancellation_is_one_durable_outcome_across_replacement() {
    let h = Harness::new();
    h.promises
        .create(CreateOptions::new("timed-canceled", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    h.transport
        .send(
            "promise.settle",
            &json!({"id": "timed-canceled", "state": "rejected_canceled", "value": {}}),
        )
        .await
        .unwrap();
    let deadline = EpochMillis::now().as_i64().saturating_add(60_000);
    let guest = timed_external_guest("timed-canceled", deadline);
    let worker = h.worker(&guest);
    let registry = h.start(&worker, "timed-canceled-run").await;
    h.run_task(&registry, "timed-canceled-run").await;

    let root = h.root("timed-canceled-run").await;
    assert!(root.is_resolved(), "{root:?}");
    assert_eq!(int(&root.value), -("rejected".len() as i64));
    let replacement = h.worker(&guest);
    let execution = replacement
        .execute(h.context("timed-canceled-run").await, vec![])
        .await
        .unwrap();
    assert_eq!(execution.output, -("rejected".len() as i64));
    assert!(matches!(
        execution.trace.as_slice(),
        [HostValue::TimedWaitUntil {
            id,
            outcome: Err(message),
            ..
        }] if id.as_str() == "timed-canceled" && message == "rejected"
    ));
}

#[tokio::test]
async fn cancellation_status_is_nonblocking_and_does_not_change_the_journal() {
    let h = Harness::new();
    let worker = h.worker(&cancellation_status_guest());
    worker.start("cancel-status", "wf", 0).await.unwrap();

    let execution = worker
        .execute(h.context("cancel-status").await, vec![])
        .await
        .unwrap();
    assert_eq!(execution.output, 0);
    assert!(execution.trace.is_empty());
    assert!(!h.exists("cancel-status/0").await);
}

#[tokio::test]
async fn changing_wait_target_or_kind_diverges_even_when_the_answers_are_identical() {
    let h = Harness::new();
    h.unpinned_root("wait").await;
    let worker = h.worker(&external_guest("first", false));
    let registry = Arc::new(worker.registry("wf"));
    h.run_task(&registry, "wait").await;
    assert!(h.root("wait").await.is_pending());

    h.promises
        .create(CreateOptions::new("other", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    for id in ["first", "other"] {
        h.promises
            .resolve(id, codec::encode(&7i64).unwrap())
            .await
            .unwrap();
    }
    for guest in [external_guest("other", false), await_missing_guest("first")] {
        let error = h
            .worker(&guest)
            .execute(h.context("wait").await, vec![])
            .await
            .unwrap_err();
        assert!(
            matches!(error, ClientError::Nondeterminism {ref child_id, ..} if child_id == "wait/0"),
            "{error:?}"
        );
    }
    h.resume(&registry, "wait").await;
    assert_eq!(int(&h.root("wait").await.value), 1);
    assert_wait(&h.root("wait/0").await, "external", "first", 0);
    assert!(!h.exists("wait/1").await);
}

#[tokio::test]
async fn external_wait_order_survives_concurrent_settlement_duplicates_and_worker_replacement() {
    let h = Harness::new();
    let guest = module(
        "one",
        "two",
        "(drop (call $external (i32.const 0) (i32.const 3)))
         (call $finish (call $external (i32.const 128) (i32.const 3)))",
    );
    let worker = h.worker(&guest);
    let registry = h.start(&worker, "ordered").await;
    h.run_task(&registry, "ordered").await;
    assert!(h.root("ordered").await.is_pending());
    assert_wait(&h.root("ordered/0").await, "external", "one", 0);
    assert!(!h.exists("ordered/1").await);
    drop(registry);
    drop(worker);

    h.promises
        .create(CreateOptions::new("two", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    let (two, one) = tokio::join!(
        biased;
        h.promises.resolve("two", codec::encode(&22i64).unwrap()),
        h.promises.resolve("one", codec::encode(&1i64).unwrap())
    );
    let second_seq = two.unwrap().settlement_seq.unwrap();
    assert!(second_seq < one.unwrap().settlement_seq.unwrap());
    let duplicate = h
        .promises
        .resolve("two", codec::encode(&333i64).unwrap())
        .await
        .unwrap();
    assert_eq!(duplicate.settlement_seq, Some(second_seq));
    assert_eq!(int(&duplicate.value), 22);

    let replacement = h.worker(&guest);
    h.resume(&Arc::new(replacement.registry("wf")), "ordered")
        .await;
    assert_eq!(int(&h.root("ordered").await.value), 2);
    assert_wait(&h.root("ordered/0").await, "external", "one", 0);
    assert_wait(&h.root("ordered/1").await, "external", "two", 1);
    let execution = replacement
        .execute(h.context("ordered").await, vec![])
        .await
        .unwrap();
    assert_eq!(
        execution.trace,
        vec![
            HostValue::External {
                id: PromiseId::new("one"),
                outcome: Ok("1".into())
            },
            HostValue::External {
                id: PromiseId::new("two"),
                outcome: Ok("22".into())
            }
        ]
    );
    assert!(!h.exists("ordered/2").await);
}

#[tokio::test]
async fn an_untagged_legacy_run_resumes_without_inserting_an_empty_wait_marker() {
    let h = Harness::new();
    let worker = h.worker(&external_guest("legacy-approval", false));
    h.promises
        .create(
            CreateOptions::new("legacy", i64::MAX)
                .param(codec::encode(&vec![0i64]).unwrap())
                .tag("workflow:fn", "wf")
                .tag("workflow:target", "nats://workers.wasm")
                .tag("workflow:module", worker.module_hash().as_str()),
        )
        .await
        .unwrap();
    let registry = Arc::new(worker.registry("wf"));
    h.run_task(&registry, "legacy").await;
    assert!(h.root("legacy").await.is_pending());
    h.promises
        .resolve("legacy-approval", codec::encode(&7i64).unwrap())
        .await
        .unwrap();
    h.resume(&registry, "legacy").await;
    assert_eq!(int(&h.root("legacy").await.value), 1);
    assert!(!h.exists("legacy/0").await);
}

#[tokio::test]
async fn a_rejected_external_promise_is_data_not_a_trap() {
    let h = Harness::new();
    let worker = h.worker(&external_guest("approval-3", false));
    let registry = h.start(&worker, "ext-3").await;
    h.run_task(&registry, "ext-3").await;
    h.promises
        .reject("approval-3", codec::encode(&"declined").unwrap())
        .await
        .unwrap();
    h.resume(&registry, "ext-3").await;

    let root = h.root("ext-3").await;
    assert!(root.is_resolved(), "{root:?}");
    assert_eq!(int(&root.value), -("\"declined\"".len() as i64));

    let replay = worker
        .execute(h.context("ext-3").await, vec![])
        .await
        .unwrap();
    assert_eq!(
        replay.trace,
        vec![HostValue::External {
            id: PromiseId::new("approval-3"),
            outcome: Err("\"declined\"".to_owned())
        }]
    );
}

#[tokio::test]
async fn awaiting_a_promise_that_is_not_external_is_terminal() {
    let h = Harness::new();
    h.promises
        .create(CreateOptions::new("plain", i64::MAX))
        .await
        .unwrap();
    let worker = h.worker(&external_guest("plain", false));
    worker.start("ext-4", "wf", 0).await.unwrap();

    let error = worker
        .execute(h.context("ext-4").await, vec![])
        .await
        .unwrap_err();

    assert!(matches!(error, ClientError::Terminal(_)), "{error:?}");
}

#[tokio::test]
async fn values_read_before_an_external_wait_are_flushed_first_and_replay_exactly() {
    let h = Harness::new();
    let worker = h.worker(&external_guest("approval-5", true));
    let registry = h.start(&worker, "ext-5").await;

    h.run_task(&registry, "ext-5").await;
    assert!(h.root("ext-5").await.is_pending());
    let flush = h.promises.get("ext-5/0").await.unwrap();
    assert_wait(&flush, "external", "approval-5", 0);
    let batch = Batch::of_promise(&flush).unwrap();
    assert_eq!(batch.len(), 1);
    assert!(matches!(batch.entries()[0], BatchEntry::Now(_)));

    h.promises
        .resolve("approval-5", codec::encode(&1i64).unwrap())
        .await
        .unwrap();
    h.resume(&registry, "ext-5").await;
    assert!(h.root("ext-5").await.is_resolved());
    assert!(!h.exists("ext-5/1").await);

    let first = worker
        .execute(h.context("ext-5").await, vec![])
        .await
        .unwrap();
    let second = worker
        .execute(h.context("ext-5").await, vec![])
        .await
        .unwrap();
    assert_eq!(first, second);
    assert!(matches!(first.trace[0], HostValue::Now(_)));
    let BatchEntry::Now(stored) = batch.entries()[0] else {
        unreachable!()
    };
    assert_eq!(first.trace[0], HostValue::Now(stored.as_i64()));
}

#[tokio::test]
async fn a_guest_that_replaces_the_external_wait_after_a_flush_diverges_on_it() {
    let h = Harness::new();
    let worker = h.worker(&external_guest("approval-6", true));
    h.unpinned_root("ext-6").await;
    let registry = Arc::new(worker.registry("wf"));
    h.run_task(&registry, "ext-6").await;

    let patched = h.worker(&rpc_guest("double", "[1]", true));
    match patched
        .execute(h.context("ext-6").await, vec![])
        .await
        .unwrap_err()
    {
        ClientError::Nondeterminism {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "ext-6/0");
            assert_eq!(expected, ChildIdentity::Function(FLUSH_FUNCTION.into()));
            assert_eq!(found, ChildIdentity::Function("double".into()));
        }
        other => panic!("expected nondeterminism, got {other:?}"),
    }
}

#[test]
fn json_args_encode_each_element_as_one_argument() {
    let args = JsonArgs::parse(b"[1,{\"a\":2}]").unwrap().encode().unwrap();
    assert_eq!(args.len(), 2);
    assert_eq!(int(&args[0]), 1);
}

#[tokio::test]
async fn component_checkpoint_skips_prefix_live_and_verifies_it_offline() {
    const GUEST: &str = r#"(component
      (import "durable:nats/workflow@1.0.0" (instance $workflow
        (export "now" (func (result s64)))
        (export "restore-checkpoint" (func (result (option s64))))
        (export "checkpoint" (func (param "state" s64)))
        (export "call" (func (param "name" string) (param "arg" s64) (result s64)))))
      (core module $heap
        (memory (export "memory") 1)
        (data (i32.const 32) "double"))
      (core instance $mem (instantiate $heap))
      (core func $now (canon lower (func $workflow "now")))
      (core func $restore (canon lower (func $workflow "restore-checkpoint")
        (memory (core memory $mem "memory"))))
      (core func $save (canon lower (func $workflow "checkpoint")))
      (core func $call (canon lower (func $workflow "call")
        (memory (core memory $mem "memory"))))
      (core module $guest
        (import "heap" "memory" (memory 1))
        (import "w" "now" (func $now (result i64)))
        (import "w" "restore" (func $restore (param i32)))
        (import "w" "save" (func $save (param i64)))
        (import "w" "call" (func $call (param i32 i32 i64) (result i64)))
        (func (export "run") (param i64) (result i64)
          (local $value i64)
          (call $restore (i32.const 0))
          (if (i32.load8_u (i32.const 0))
            (then (local.set $value (i64.load (i32.const 8))))
            (else
              (drop (call $now))
              (local.set $value (i64.const 21))
              (call $save (local.get $value))))
          (drop (call $now))
          (call $call (i32.const 32) (i32.const 6) (local.get $value))))
      (core instance $guest (instantiate $guest
        (with "heap" (instance $mem))
        (with "w" (instance
          (export "now" (func $now))
          (export "restore" (func $restore))
          (export "save" (func $save))
          (export "call" (func $call))))))
      (func (export "run") (param "input" s64) (result s64)
        (canon lift (core func $guest "run"))))"#;

    let h = Harness::new();
    let worker = h.worker(GUEST);
    worker.start("checkpoint", "wf", 0).await.unwrap();
    let mut registry = worker.checkpoint_registry("wf");
    h.add_functions(&mut registry);
    let registry = Arc::new(registry);
    // Abandon the first attempt after the tail child settles.
    let first = worker
        .execute(h.context("checkpoint").await, vec![])
        .await
        .unwrap();
    assert_eq!(first.output, 42);
    let resumed = h
        .worker(GUEST)
        .execute(h.context("checkpoint").await, vec![])
        .await
        .unwrap();
    assert_eq!(resumed.output, first.output);
    assert_eq!(resumed.trace, first.trace[1..]);
    h.run_task(&registry, "checkpoint").await;
    assert_eq!(h.doubled.load(Ordering::SeqCst), 1);
    let root = h.root("checkpoint").await;
    assert_eq!(int(&root.value), 42);
    let marker = h.root("checkpoint/0").await;
    let tail = h.root("checkpoint/1").await;
    assert_eq!(Batch::of_promise(&marker).unwrap().len(), 1);
    assert_eq!(Batch::of_promise(&tail).unwrap().len(), 1);
    let data = json!({
        "version":1, "origin":"test", "revision":1,
        "root":root, "children":[marker, tail], "references":[]
    });
    let capture = Capture::parse(&serde_json::to_vec(&data).unwrap()).unwrap();
    let binary = wat::parse_str(GUEST).unwrap();
    let patch = wat::parse_str(GUEST.replace("i64.const 21", "i64.const 22")).unwrap();
    let report = capture.replay(&binary, Some(&patch)).await;
    assert_eq!(report.original.outcome, Outcome::Match, "{report}");
    assert_eq!(report.original.unused_values, 0);
    assert_eq!(report.original.denied_writes, 0);
    assert!(
        matches!(report.patch.unwrap().outcome, Outcome::Diverged { position, .. } if position == "checkpoint/0")
    );
}
