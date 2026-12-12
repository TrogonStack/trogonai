//! Batch replay of pending runs. All run against `LocalNetwork`, no Docker or
//! NATS needed.

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::network::{LocalNetwork, Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient, SearchOptions};
use durable_nats_sdk::recorded::UUID_FUNCTION;
use durable_nats_sdk::replay::{replay_pending, PendingOptions, ReplayOutcome};
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::{process_task, Registry};
use futures::Stream;

struct Recording {
    inner: LocalNetwork,
    kinds: Mutex<Vec<String>>,
}

#[async_trait]
impl Network for Recording {
    async fn send(&self, request_json: String) -> Result<String> {
        let kind = serde_json::from_str::<serde_json::Value>(&request_json).unwrap()["kind"]
            .as_str()
            .unwrap()
            .to_owned();
        self.kinds.lock().unwrap().push(kind);
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }
}

struct Harness {
    net: Arc<Recording>,
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl Harness {
    fn new() -> Self {
        let net = Arc::new(Recording {
            inner: LocalNetwork::new(),
            kinds: Mutex::new(vec![]),
        });
        let transport = Arc::new(Transport::new(net.clone(), "test"));
        Self {
            net,
            promises: PromiseClient::new(transport.clone()),
            transport,
        }
    }

    async fn start(&self, id: &str, fn_name: &str) {
        self.promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:target", "nats://workers.test")
                    .tag("workflow:fn", fn_name),
            )
            .await
            .expect("create root");
    }

    async fn run(&self, registry: &Arc<Registry>, id: &str) {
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

fn text(s: &str) -> Value {
    codec::encode(&s).unwrap()
}

fn echo(registry: &mut Registry, name: &'static str) {
    registry.register(name, move |_ctx, _args| async move { Ok(text(name)) });
}

fn step_then_sleep(first: &'static str) -> Registry {
    let mut r = Registry::new();
    echo(&mut r, "a");
    echo(&mut r, "b");
    r.register("wf", move |ctx, _| async move {
        ctx.step(first, vec![]).await?;
        ctx.sleep(Duration::from_secs(3600)).await?;
        Ok(text("done"))
    });
    r
}

#[tokio::test]
async fn mixed_outcomes_are_counted_and_block_the_verdict() {
    let h = Harness::new();

    h.start("a-new", "wf").await;

    h.start("b-waiting", "wf").await;
    h.run(&Arc::new(step_then_sleep("a")), "b-waiting").await;

    h.start("c-old", "wf").await;
    h.run(&Arc::new(step_then_sleep("b")), "c-old").await;

    h.start("d-other", "other").await;

    let report = replay_pending(
        h.transport.clone(),
        &step_then_sleep("a"),
        "wf",
        PendingOptions::default(),
    )
    .await
    .unwrap();

    let ids: Vec<&str> = report.runs.iter().map(|r| r.root_id.as_str()).collect();
    assert_eq!(ids, ["a-new", "b-waiting", "c-old"]);
    assert_eq!(report.counts.new_effect, 1);
    assert_eq!(report.counts.frontier, 1);
    assert_eq!(report.counts.diverged, 1);
    assert_eq!(report.counts.completed, 0);
    assert!(!report.safe_to_deploy());
    assert!(matches!(
        report.runs[2].outcome,
        ReplayOutcome::Diverged { .. }
    ));
}

#[tokio::test]
async fn frontier_and_completed_runs_are_safe_to_deploy() {
    let h = Harness::new();
    h.start("w-1", "wf").await;
    h.run(&Arc::new(step_then_sleep("a")), "w-1").await;
    h.start("n-1", "noop").await;

    let mut patched = step_then_sleep("a");
    patched.register("noop", |_ctx, _| async move { Ok(text("done")) });

    let wf = replay_pending(
        h.transport.clone(),
        &patched,
        "wf",
        PendingOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(wf.counts.frontier, 1);
    assert!(wf.safe_to_deploy());
    assert!(!wf.inventory_uncertain);

    let noop = replay_pending(
        h.transport.clone(),
        &patched,
        "noop",
        PendingOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(noop.counts.completed, 1);
    assert!(noop.safe_to_deploy());
    assert!(!noop.inventory_uncertain);
}

#[tokio::test]
async fn no_pending_runs_is_safe() {
    let h = Harness::new();
    let report = replay_pending(
        h.transport.clone(),
        &step_then_sleep("a"),
        "wf",
        PendingOptions::default(),
    )
    .await
    .unwrap();
    assert!(report.runs.is_empty());
    assert!(report.safe_to_deploy());
}

#[tokio::test]
async fn search_exposes_inventory_token_metadata() {
    let h = Harness::new();
    h.start("run-0", "noop").await;

    let page = h
        .promises
        .search(SearchOptions {
            state: Some("pending".to_owned()),
            tags: [("workflow:fn".to_owned(), "noop".to_owned())].into(),
            ..Default::default()
        })
        .await
        .unwrap();

    assert!(page.inventory_token.is_some());
}

#[tokio::test]
async fn pagination_follows_cursors_and_limit_stops_early() {
    let h = Harness::new();
    for i in 0..7 {
        h.start(&format!("run-{i}"), "noop").await;
    }
    let mut registry = Registry::new();
    registry.register("noop", |_ctx, _| async move { Ok(text("done")) });

    let page = PromiseClient::new(h.transport.clone())
        .search(SearchOptions {
            state: Some("pending".to_owned()),
            tags: [("workflow:fn".to_owned(), "noop".to_owned())].into(),
            limit: Some(3),
            cursor: None,
            inventory_token: None,
        })
        .await
        .unwrap();
    assert_eq!(page.promises.len(), 3);
    assert!(page.cursor.is_some());

    let all = replay_pending(
        h.transport.clone(),
        &registry,
        "noop",
        PendingOptions {
            page_size: Some(3),
            limit: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(all.runs.len(), 7);
    assert_eq!(all.counts.completed, 7);

    let limited = replay_pending(
        h.transport.clone(),
        &registry,
        "noop",
        PendingOptions {
            page_size: Some(3),
            limit: Some(4),
        },
    )
    .await
    .unwrap();
    assert_eq!(limited.runs.len(), 4);
    assert_eq!(limited.runs[3].root_id, "run-3");
    assert!(limited.truncated);
    assert!(!limited.inventory_uncertain);
    assert!(!limited.safe_to_deploy());
}

#[tokio::test]
async fn zero_limit_fails_closed_when_roots_exist() {
    let h = Harness::new();
    h.start("run-0", "noop").await;
    let mut registry = Registry::new();
    registry.register("noop", |_ctx, _| async move { Ok(text("done")) });

    let report = replay_pending(
        h.transport.clone(),
        &registry,
        "noop",
        PendingOptions {
            limit: Some(0),
            ..PendingOptions::default()
        },
    )
    .await
    .unwrap();

    assert!(report.runs.is_empty());
    assert!(report.truncated);
    assert!(!report.safe_to_deploy());
}

#[tokio::test]
async fn children_and_markers_are_not_roots() {
    let h = Harness::new();
    h.start("root", "wf").await;
    for (id, extra) in [
        ("root/0", ("workflow:timer", "true")),
        ("root/1", ("workflow:other", "x")),
        ("root/version/c", ("workflow:version", "c")),
        ("root/inflight/0", ("workflow:marker", "inflight")),
    ] {
        h.promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:fn", "wf")
                    .tag("workflow:branch", "root")
                    .tag(extra.0, extra.1),
            )
            .await
            .unwrap();
    }

    let mut registry = Registry::new();
    registry.register("wf", |_ctx, _| async move { Ok(text("done")) });
    let report = replay_pending(
        h.transport.clone(),
        &registry,
        "wf",
        PendingOptions::default(),
    )
    .await
    .unwrap();
    let ids: Vec<&str> = report.runs.iter().map(|r| r.root_id.as_str()).collect();
    assert_eq!(ids, ["root"]);
}

#[tokio::test]
async fn recorded_uuid_children_are_not_pending_roots() {
    let h = Harness::new();
    h.start("root", "wf").await;
    h.promises
        .create(
            CreateOptions::new("root/0", i64::MAX)
                .tag("workflow:fn", UUID_FUNCTION)
                .tag("workflow:branch", "root"),
        )
        .await
        .unwrap();

    let registry = Arc::new(Registry::new());
    let report = replay_pending(
        h.transport.clone(),
        &registry,
        UUID_FUNCTION,
        PendingOptions::default(),
    )
    .await
    .unwrap();

    assert!(report.runs.is_empty());
    assert!(report.safe_to_deploy());
}

#[tokio::test]
async fn replaying_pending_runs_only_reads() {
    let h = Harness::new();
    h.start("r-1", "wf").await;
    h.run(&Arc::new(step_then_sleep("a")), "r-1").await;
    h.net.kinds.lock().unwrap().clear();

    replay_pending(
        h.transport.clone(),
        &step_then_sleep("a"),
        "wf",
        PendingOptions::default(),
    )
    .await
    .unwrap();

    let kinds = h.net.kinds.lock().unwrap().clone();
    assert!(kinds.contains(&"promise.search".to_owned()));
    assert!(
        kinds
            .iter()
            .all(|k| k == "promise.get" || k == "promise.search"),
        "wrote: {kinds:?}"
    );
}
