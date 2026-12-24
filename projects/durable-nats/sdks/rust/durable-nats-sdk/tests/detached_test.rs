//! Tests for `ctx.detached`: fire-and-forget child promise semantics.
//!
//! Uses `LocalNetwork` only; no Docker required.

use std::sync::Arc;

use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{ChildIdSequencer, EffectsCache};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::worker::Registry;

// ─── Helpers ─────────────────────────────────────────────────────────────────

fn make_transport() -> Arc<Transport> {
    let network = Arc::new(LocalNetwork::new());
    Arc::new(Transport::new(network, "test"))
}

fn make_context(transport: Arc<Transport>, task_id: &str) -> Context {
    Context::new(
        task_id,
        1,
        0,
        Arc::new(EffectsCache::new()),
        Arc::new(ChildIdSequencer::new()),
        Arc::new(Registry::new()),
        transport,
        Arc::new(DependencyMap::new()),
    )
}

// ─── Test 1: child promise ID is <parent>/0 ───────────────────────────────────

#[tokio::test]
async fn detached_child_id_is_parent_slash_zero() {
    let transport = make_transport();
    let promises = PromiseClient::new(transport.clone());

    // Create the parent promise so the server knows about it.
    let parent_id = "detached-parent-1";
    promises
        .create(CreateOptions::new(parent_id, i64::MAX))
        .await
        .expect("create parent promise failed");

    let ctx = make_context(transport.clone(), parent_id);

    let child_id = ctx
        .detached("some-fn", vec![])
        .await
        .expect("detached failed");

    assert_eq!(
        child_id,
        format!("{parent_id}/0"),
        "child promise ID must be <parent>/0"
    );
}

// ─── Test 2: parent can be settled while child is still pending ───────────────

#[tokio::test]
async fn detached_parent_settles_while_child_pending() {
    let transport = make_transport();
    let promises = PromiseClient::new(transport.clone());

    let parent_id = "detached-parent-2";

    // Create parent promise.
    promises
        .create(CreateOptions::new(parent_id, i64::MAX))
        .await
        .expect("create parent");

    let ctx = make_context(transport.clone(), parent_id);

    // Fire detached child; does NOT await.
    let child_id = ctx
        .detached("child-fn", vec![])
        .await
        .expect("detached failed");

    // Settle the parent immediately (simulating the parent function completing).
    let resolved_val = codec::encode(&"parent done").unwrap();
    let parent_settled = promises
        .resolve(parent_id, resolved_val)
        .await
        .expect("resolve parent");

    // Parent is now settled (resolved).
    assert!(parent_settled.is_resolved(), "parent must be resolved");

    // The child promise must still exist and be pending.
    let child = promises
        .get(&child_id)
        .await
        .expect("get child promise failed");

    assert!(
        child.is_pending(),
        "child promise must still be pending after parent settles; got state: {}",
        child.state
    );
}

// ─── Test 3: child promise ID is independent for each detached call ───────────

#[tokio::test]
async fn detached_sequential_calls_produce_sequential_ids() {
    let transport = make_transport();
    let promises = PromiseClient::new(transport.clone());

    let parent_id = "detached-parent-3";
    promises
        .create(CreateOptions::new(parent_id, i64::MAX))
        .await
        .expect("create parent");

    let ctx = make_context(transport.clone(), parent_id);

    let child0 = ctx.detached("fn-a", vec![]).await.expect("detached 0");
    let child1 = ctx.detached("fn-b", vec![]).await.expect("detached 1");

    assert_eq!(child0, format!("{parent_id}/0"));
    assert_eq!(child1, format!("{parent_id}/1"));

    // Both children must be independently pending.
    let p0 = promises.get(&child0).await.expect("get child0");
    let p1 = promises.get(&child1).await.expect("get child1");

    assert!(p0.is_pending(), "child0 must be pending");
    assert!(p1.is_pending(), "child1 must be pending");
}
