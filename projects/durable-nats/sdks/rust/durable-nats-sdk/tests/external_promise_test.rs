//! `ctx.external`, `ctx.await_handle`, and `ctx.detached_with`. LocalNetwork only.

use std::sync::Arc;

use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{ChildIdSequencer, EffectsCache, ParamHeaders};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::worker::{process_task, Registry};

async fn setup(run_id: &str) -> (Context, PromiseClient) {
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let promises = PromiseClient::new(transport.clone());
    promises
        .create(CreateOptions::new(run_id, i64::MAX).tag("workflow:target", "nats://workers.test"))
        .await
        .unwrap();
    let ctx = Context::new(
        run_id,
        1,
        0,
        Arc::new(EffectsCache::new()),
        Arc::new(ChildIdSequencer::new()),
        Arc::new(Registry::new()),
        transport,
        Arc::new(DependencyMap::new()),
    );
    (ctx, promises)
}

async fn run_task(transport: &Arc<Transport>, registry: &Arc<Registry>, id: &str) {
    let resp = transport
        .send("task.get", serde_json::json!({ "id": id }))
        .await
        .expect("task.get");
    let version = resp.data["task"]["version"].as_i64().unwrap() as i32;
    process_task(
        registry.clone(),
        transport.clone(),
        id,
        version,
        "pid",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .expect("process_task");
}

async fn start(transport: &Arc<Transport>, id: &str) {
    PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new(id, i64::MAX)
                .tag("workflow:target", "nats://workers.test")
                .tag("workflow:fn", "wf"),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_pending_external_promise_is_tagged_suspends_the_task_and_resumes_when_settled() {
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let promises = PromiseClient::new(transport.clone());
    let mut registry = Registry::new();
    registry.register("wf", |ctx, _| async move { ctx.external("approval").await });
    let registry = Arc::new(registry);
    start(&transport, "ext-run-1").await;

    run_task(&transport, &registry, "ext-run-1").await;

    assert!(promises.get("ext-run-1").await.unwrap().is_pending());
    let promise = promises.get("approval").await.unwrap();
    assert!(promise.is_pending());
    assert_eq!(
        promise.tags.get("workflow:external").map(String::as_str),
        Some("true")
    );

    promises
        .resolve("approval", codec::encode(&"yes").unwrap())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    run_task(&transport, &registry, "ext-run-1").await;

    let root = promises.get("ext-run-1").await.unwrap();
    assert!(root.is_resolved());
    assert_eq!(
        codec::decode::<String>(&root.value).unwrap().unwrap(),
        "yes"
    );
}

#[tokio::test]
async fn a_settled_external_promise_returns_its_stored_outcome_every_time() {
    let (ctx, promises) = setup("ext-run-2").await;
    let _ = ctx.external("approval").await;
    promises
        .resolve("approval", codec::encode(&"yes").unwrap())
        .await
        .unwrap();

    for _ in 0..2 {
        let value = ctx.external("approval").await.unwrap();
        assert_eq!(codec::decode::<String>(&value).unwrap().unwrap(), "yes");
    }
}

#[tokio::test]
async fn a_rejected_external_promise_is_a_rejection() {
    let (ctx, promises) = setup("ext-run-3").await;
    let _ = ctx.external("approval").await;
    promises
        .reject("approval", codec::encode(&"no").unwrap())
        .await
        .unwrap();

    assert!(matches!(
        ctx.external("approval").await.unwrap_err(),
        ClientError::Rejected(_)
    ));
}

#[tokio::test]
async fn a_promise_that_is_not_external_cannot_be_awaited_as_one() {
    let (ctx, promises) = setup("ext-run-4").await;
    promises
        .create(CreateOptions::new("plain", i64::MAX))
        .await
        .unwrap();

    assert!(matches!(
        ctx.external("plain").await.unwrap_err(),
        ClientError::Terminal(_)
    ));
}

#[tokio::test]
async fn a_missing_handle_is_terminal_and_is_not_created() {
    let (ctx, promises) = setup("ext-run-5").await;

    assert!(matches!(
        ctx.await_handle("ghost").await.unwrap_err(),
        ClientError::Terminal(_)
    ));
    assert!(promises.get("ghost").await.is_err());
}

#[tokio::test]
async fn awaiting_a_detached_handle_suspends_then_returns_the_child_result() {
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let promises = PromiseClient::new(transport.clone());
    let mut registry = Registry::new();
    registry.register("wf", |ctx, _| async move {
        let handle = ctx.detached("child", vec![]).await?;
        ctx.await_handle(&handle).await
    });
    let registry = Arc::new(registry);
    start(&transport, "ext-run-6").await;

    run_task(&transport, &registry, "ext-run-6").await;
    assert!(promises.get("ext-run-6").await.unwrap().is_pending());

    promises
        .resolve("ext-run-6/0", codec::encode(&5i64).unwrap())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    run_task(&transport, &registry, "ext-run-6").await;

    let root = promises.get("ext-run-6").await.unwrap();
    assert!(root.is_resolved());
    assert_eq!(codec::decode::<i64>(&root.value).unwrap().unwrap(), 5);
}

#[tokio::test]
async fn detached_with_stores_the_headers_on_the_child_param() {
    let (ctx, promises) = setup("ext-run-7").await;

    let handle = ctx
        .detached_with(
            "child",
            vec![],
            &ParamHeaders::new().with("workflow:journal", "[]"),
        )
        .await
        .unwrap();

    let child = promises.get(&handle).await.unwrap();
    assert_eq!(
        child
            .param
            .headers
            .as_ref()
            .and_then(|h| h.get("workflow:journal"))
            .map(String::as_str),
        Some("[]")
    );
}
