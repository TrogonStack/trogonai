//! Replay call labels for one-time external waits and durable timers.

use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::codec;
use durable_nats_sdk::context::{CallKind, DependencyMap};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::replay::{replay, ReplayOutcome, StoredOutcome};
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::{process_task, Registry};

fn text(value: &str) -> Value {
    codec::encode(&value).expect("encode")
}

async fn start(transport: &Arc<Transport>, id: &str) {
    PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new(id, i64::MAX)
                .tag("workflow:target", "nats://workers.test")
                .tag("workflow:fn", "wf"),
        )
        .await
        .expect("create root");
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

#[tokio::test]
async fn replay_labels_a_one_time_approval_as_external() {
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let promises = PromiseClient::new(transport.clone());
    let mut registry = Registry::new();
    registry.register("wf", |ctx, _| async move {
        ctx.external("approval").await?;
        Ok(text("done"))
    });
    start(&transport, "external-replay-label").await;
    promises
        .create(CreateOptions::new("approval", i64::MAX).tag("workflow:external", "true"))
        .await
        .expect("create external wait");

    let report = replay(transport.clone(), &registry, "external-replay-label")
        .await
        .expect("replay");

    assert!(matches!(
        report.outcome,
        ReplayOutcome::Frontier { ref child_id } if child_id == "approval"
    ));
    assert_eq!(report.calls.len(), 1);
    let call = &report.calls[0];
    assert_eq!(call.kind, CallKind::External);
    assert_eq!(call.child_id, "approval");
    assert_eq!(call.seq, 0);
    assert_eq!(report.to_json()["calls"][0]["kind"], "External");
    assert!(matches!(call.stored, StoredOutcome::Pending));
}

#[tokio::test]
async fn replay_labels_a_real_timer_as_sleep_after_approval() {
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let mut registry = Registry::new();
    registry.register("wf", |ctx, _| async move {
        ctx.external("approval").await?;
        ctx.sleep(Duration::from_secs(3600)).await?;
        Ok(text("done"))
    });
    let registry = Arc::new(registry);
    start(&transport, "sleep-replay-label").await;
    let promises = PromiseClient::new(transport.clone());
    promises
        .create(CreateOptions::new("approval", i64::MAX).tag("workflow:external", "true"))
        .await
        .expect("create approval");
    promises
        .resolve("approval", text("approved"))
        .await
        .expect("approve");
    run_task(&transport, &registry, "sleep-replay-label").await;

    let report = replay(transport.clone(), &registry, "sleep-replay-label")
        .await
        .expect("replay");

    assert!(matches!(
        report.outcome,
        ReplayOutcome::Frontier { ref child_id } if child_id == "sleep-replay-label/0"
    ));
    assert_eq!(report.calls.len(), 2);
    let approval = &report.calls[0];
    assert_eq!(approval.kind, CallKind::External);
    assert_eq!(approval.seq, 0);
    assert!(matches!(approval.stored, StoredOutcome::Resolved(_)));
    let call = &report.calls[1];
    assert_eq!(call.seq, 0);
    assert_eq!(report.to_json()["calls"][1]["kind"], "Sleep");
    assert_eq!(call.kind, CallKind::Sleep);
    assert_eq!(call.child_id, "sleep-replay-label/0");
    assert!(matches!(call.stored, StoredOutcome::Pending));
}
