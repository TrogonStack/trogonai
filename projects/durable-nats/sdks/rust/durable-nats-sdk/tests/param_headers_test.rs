//! Param headers on children, `peek_next`, `flush`, and `ClientError::Terminal`.
//! All run against `LocalNetwork`.

use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{
    ArgsDigest, ChildIdSequencer, ChildIdentity, DurableEngine, EffectsCache, ParamHeaders,
};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::{LocalNetwork, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::recorded::FLUSH_FUNCTION;
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::{process_task, Registry};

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

    async fn context(&self, run_id: &str) -> Context {
        let cache = Arc::new(EffectsCache::new());
        DurableEngine::new(self.transport.clone())
            .load_cache(run_id, &cache)
            .await
            .expect("load journal");
        let mut registry = Registry::new();
        registry.register("double", |_, args| async move {
            let n = codec::decode::<i64>(&args[0]).unwrap().unwrap();
            codec::encode(&(n * 2))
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
}

fn batch(value: &str) -> ParamHeaders {
    ParamHeaders::new().with("test:batch", value)
}

#[tokio::test]
async fn step_with_stores_headers_on_the_param_and_keeps_the_args_digest() {
    let h = Harness::new();
    h.promises
        .create(CreateOptions::new("hs", i64::MAX))
        .await
        .unwrap();
    let ctx = h.context("hs").await;

    let value = ctx
        .step_with("double", vec![codec::encode(&4i64).unwrap()], &batch("a"))
        .await
        .unwrap();

    assert_eq!(codec::decode::<i64>(&value).unwrap(), Some(8));
    let child = h.promises.get("hs/0").await.unwrap();
    assert_eq!(ParamHeaders::of(&child), batch("a"));
    let plain = ArgsDigest::of(&[codec::encode(&4i64).unwrap()]).unwrap();
    assert_eq!(ArgsDigest::stored(&child), Some(plain));
}

#[tokio::test]
async fn sleep_with_stores_headers_on_the_timer() {
    let h = Harness::new();
    h.promises
        .create(CreateOptions::new("sl", i64::MAX))
        .await
        .unwrap();
    let ctx = h.context("sl").await;

    let _ = ctx.sleep_with(Duration::from_secs(3600), &batch("t")).await;

    let timer = h.promises.get("sl/0").await.unwrap();
    assert_eq!(ChildIdentity::of(&timer), ChildIdentity::Timer);
    assert_eq!(ParamHeaders::of(&timer), batch("t"));
}

#[tokio::test]
async fn flush_settles_a_child_that_carries_the_headers_and_replays() {
    let h = Harness::new();
    h.promises
        .create(CreateOptions::new("fl", i64::MAX))
        .await
        .unwrap();
    h.context("fl").await.flush(&batch("f")).await.unwrap();

    let child = h.promises.get("fl/0").await.unwrap();
    assert!(child.is_resolved());
    assert_eq!(
        ChildIdentity::of(&child),
        ChildIdentity::Function(FLUSH_FUNCTION.into())
    );
    assert_eq!(ParamHeaders::of(&child), batch("f"));

    h.context("fl").await.flush(&batch("f")).await.unwrap();
    assert!(h.promises.get("fl/1").await.is_err());
}

#[tokio::test]
async fn flush_against_a_different_child_is_a_divergence() {
    let h = Harness::new();
    h.promises
        .create(CreateOptions::new("fd", i64::MAX))
        .await
        .unwrap();
    h.context("fd")
        .await
        .step("double", vec![codec::encode(&1i64).unwrap()])
        .await
        .unwrap();

    let error = h.context("fd").await.flush(&batch("f")).await.unwrap_err();

    assert!(
        matches!(error, ClientError::Nondeterminism { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn peek_next_reports_the_id_and_the_stored_child_without_claiming() {
    let h = Harness::new();
    h.promises
        .create(CreateOptions::new("pk", i64::MAX))
        .await
        .unwrap();
    let ctx = h.context("pk").await;

    let before = ctx.peek_next().await;
    assert_eq!(before.id, "pk/0");
    assert!(before.stored.is_none());

    ctx.step_with("double", vec![codec::encode(&1i64).unwrap()], &batch("p"))
        .await
        .unwrap();
    assert_eq!(ctx.peek_next().await.id, "pk/1");

    let replay = h.context("pk").await;
    let next = replay.peek_next().await;
    assert_eq!(next.id, "pk/0");
    assert_eq!(ParamHeaders::of(&next.stored.unwrap()), batch("p"));
    assert_eq!(replay.peek_next().await.id, "pk/0");
}

#[tokio::test]
async fn a_child_created_with_other_headers_fails_transiently() {
    let h = Harness::new();
    h.promises
        .create(CreateOptions::new("tr", i64::MAX))
        .await
        .unwrap();
    let ctx = h.context("tr").await;
    let args = vec![codec::encode(&1i64).unwrap()];

    let winner = h.context("tr").await;
    winner
        .step_with("double", args.clone(), &batch("first"))
        .await
        .unwrap();

    let error = ctx
        .step_with("double", args, &batch("second"))
        .await
        .unwrap_err();
    assert!(matches!(error, ClientError::Transient(_)), "{error:?}");
}

#[tokio::test]
async fn terminal_error_rejects_the_task_without_consuming_a_retry() {
    let h = Harness::new();
    h.promises
        .create(
            CreateOptions::new("term", i64::MAX)
                .tag("workflow:target", "nats://workers.test")
                .tag("workflow:fn", "wf"),
        )
        .await
        .unwrap();
    let mut registry = Registry::new();
    registry.register("wf", |_, _| async {
        Err::<Value, _>(ClientError::Terminal("boom".into()))
    });
    let registry = Arc::new(registry);

    let resp = h
        .transport
        .send("task.get", serde_json::json!({ "id": "term" }))
        .await
        .unwrap();
    let version = resp.data["task"]["version"].as_i64().unwrap() as i32;
    process_task(
        registry,
        h.transport.clone(),
        "term",
        version,
        "pid",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .unwrap();

    let root = h.promises.get("term").await.unwrap();
    assert!(root.is_settled() && !root.is_resolved());
    assert_eq!(root.value.data.as_deref(), Some("boom"));
}
