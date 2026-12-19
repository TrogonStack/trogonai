//! Deterministic race and timed-wait coverage on the in-process backend.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::client::Client;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{CallKind, Context, DependencyMap, Race};
use durable_nats_sdk::durable::ChildIdSequencer;
use durable_nats_sdk::engine::{ENGINE_INFO_CAPABILITY, ENGINE_INFO_SCOPE};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{Network, NetworkConnectionState, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient, SearchOptions};
use durable_nats_sdk::replay::{replay, ReplayOutcome};
use durable_nats_sdk::wire::{DurablePromise, Value as WireValue, VERSION};
use durable_nats_sdk::worker::{process_task, Registry};
use futures::Stream;
use serde_json::{json, Value};

const TARGET: &str = "nats://workers.test";

struct Harness {
    net: Arc<LocalNetwork>,
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl Harness {
    fn new() -> Self {
        Self::with_network(Arc::new(LocalNetwork::new()))
    }

    fn with_network(network: Arc<LocalNetwork>) -> Self {
        let transport = Arc::new(Transport::new(network.clone(), "test"));
        Self {
            net: network,
            promises: PromiseClient::new(transport.clone()),
            transport,
        }
    }

    fn transport(&self) -> Arc<Transport> {
        self.transport.clone()
    }

    async fn create_root(&self, id: &str, function: &str, timeout_at: i64) -> DurablePromise {
        let (root, _) = self
            .promises
            .create(
                CreateOptions::new(id, timeout_at)
                    .tag("workflow:target", TARGET)
                    .tag("workflow:fn", function),
            )
            .await
            .expect("create root");
        root
    }

    async fn create_child(&self, id: &str, function: &str, parent: &str) -> DurablePromise {
        let (child, _) = self
            .promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:fn", function)
                    .tag("workflow:target", TARGET)
                    .tag("workflow:branch", parent),
            )
            .await
            .expect("create child");
        child
    }

    async fn run(&self, registry: &Arc<Registry>, id: &str) -> Result<()> {
        let response = self.transport.send("task.get", json!({ "id": id })).await?;
        let version = response.data["task"]["version"].as_i64().unwrap() as i32;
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
    }

    async fn get(&self, id: &str) -> DurablePromise {
        self.promises.get(id).await.expect("get promise")
    }

    async fn send_at(&self, kind: &str, data: Value, now: i64) -> Value {
        let request = json!({
            "kind": kind,
            "head": {
                "corrId": "debug-time",
                "version": VERSION,
                "workflow:debug_time": now,
            },
            "data": data,
        });
        let raw = self
            .net
            .send(request.to_string())
            .await
            .expect("debug-time request");
        serde_json::from_str(&raw).expect("response json")
    }
}

fn encoded(value: impl serde::Serialize) -> WireValue {
    codec::encode(&value).expect("encode")
}

fn decode<T: serde::de::DeserializeOwned>(value: &WireValue) -> T {
    codec::decode(value).expect("decode").expect("present")
}

async fn race_two_children(ctx: Context, _args: Vec<WireValue>) -> Result<WireValue> {
    let outcome = ctx
        .race(
            Race::new()
                .step("child-a", vec![])
                .timeout(Duration::from_secs(120))
                .step("child-b", vec![])
                .timeout(Duration::from_secs(120)),
        )
        .await?;
    Ok(encoded(outcome.branch))
}

fn registry_with(function: &str) -> Arc<Registry> {
    let mut registry = Registry::new();
    match function {
        "race-two-children" => registry.register("race-two-children", race_two_children),
        "race-two-children-catching-errors" => {
            registry.register(
                "race-two-children-catching-errors",
                |ctx, _args| async move {
                    let outcome = ctx
                        .race(
                            Race::new()
                                .step("child-a", vec![])
                                .timeout(Duration::from_secs(120))
                                .step("child-b", vec![])
                                .timeout(Duration::from_secs(120)),
                        )
                        .await?;
                    let text = match outcome.value {
                        Ok(_) => format!("ok:branch-{}", outcome.branch),
                        Err(error) => format!("error:branch-{}:{error}", outcome.branch),
                    };
                    Ok(encoded(text))
                },
            );
        }
        "timed-wait" => registry.register("timed-wait", |ctx, _args| async move {
            let result = ctx
                .timed_wait_until(
                    "approval",
                    durable_nats_sdk::recorded::EpochMillis::new(4_000_000_000_000),
                )
                .await;
            let text = match result {
                Ok(value) => format!(
                    "ok:{}",
                    String::from_utf8_lossy(value.data.as_deref().unwrap_or_default().as_bytes())
                ),
                Err(error) => format!("error:{error}"),
            };
            Ok(encoded(text))
        }),
        "two-timers" => registry.register("two-timers", |ctx, _args| async move {
            let outcome = ctx
                .race(
                    Race::new()
                        .timer_until(durable_nats_sdk::recorded::EpochMillis::new(
                            4_000_000_000_000,
                        ))
                        .timer_until(durable_nats_sdk::recorded::EpochMillis::new(
                            4_000_000_000_000,
                        )),
                )
                .await?;
            Ok(encoded(outcome.branch))
        }),
        "timer-then-earlier-timer" => {
            registry.register("timer-then-earlier-timer", |ctx, _args| async move {
                let outcome = ctx
                    .race(
                        Race::new()
                            .timer_until(durable_nats_sdk::recorded::EpochMillis::new(
                                4_000_000_060_000,
                            ))
                            .timer_until(durable_nats_sdk::recorded::EpochMillis::new(
                                4_000_000_000_000,
                            )),
                    )
                    .await?;
                Ok(encoded(outcome.branch))
            })
        }
        _ => panic!("unknown function {function}"),
    }
    Arc::new(registry)
}

async fn assert_replay_completes(transport: Arc<Transport>, registry: &Arc<Registry>, root: &str) {
    let report = replay(transport, registry, root).await.expect("replay");
    assert!(
        matches!(report.outcome, ReplayOutcome::Completed { .. }),
        "{:?}",
        report.outcome
    );
    assert!(
        !matches!(report.outcome, ReplayOutcome::Diverged { .. }),
        "{:?}",
        report.outcome
    );
}

#[tokio::test]
async fn race_uses_settlement_sequence_and_records_a_replayable_choice() {
    let h = Harness::new();
    let registry = registry_with("race-two-children");
    h.create_root("race-order", "race-two-children", i64::MAX)
        .await;

    h.run(&registry, "race-order").await.unwrap();
    assert!(h.get("race-order/0").await.is_pending(), "choice child");
    assert!(h.get("race-order/1").await.is_pending(), "branch 0");
    assert!(h.get("race-order/2").await.is_pending(), "branch 1");
    assert!(
        h.promises.get("race-order/3").await.is_err(),
        "no extra child"
    );

    h.promises
        .resolve("race-order/2", encoded("b"))
        .await
        .unwrap();
    h.promises
        .resolve("race-order/1", encoded("a"))
        .await
        .unwrap();

    h.run(&registry, "race-order").await.unwrap();
    let root = h.get("race-order").await;
    assert!(root.is_resolved(), "{}", root.state);
    assert_eq!(decode::<usize>(&root.value), 1);

    let choice = h.get("race-order/0").await;
    assert!(choice.is_resolved());
    let choice: serde_json::Value = decode(&choice.value);
    assert_eq!(choice["winner"], 1);
    assert_eq!(choice["promise_id"], "race-order/2");
    assert_eq!(choice["branches"][0]["id"], "race-order/1");
    assert_eq!(choice["branches"][1]["id"], "race-order/2");

    assert_replay_completes(h.transport(), &registry, "race-order").await;
}

#[tokio::test]
async fn race_with_an_erroring_first_branch_returns_the_typed_rejection() {
    let h = Harness::new();
    let registry = registry_with("race-two-children-catching-errors");
    h.create_root("race-error", "race-two-children-catching-errors", i64::MAX)
        .await;

    h.run(&registry, "race-error").await.unwrap();
    h.promises
        .reject(
            "race-error/1",
            WireValue {
                headers: None,
                data: Some("denied".to_owned()),
            },
        )
        .await
        .unwrap();
    h.promises
        .resolve("race-error/2", encoded("b"))
        .await
        .unwrap();

    h.run(&registry, "race-error").await.unwrap();
    let root = h.get("race-error").await;
    assert!(root.is_resolved(), "{}", root.state);
    let text: String = decode(&root.value);
    assert!(text.contains("error:branch-0"), "{text}");
    assert!(text.contains("denied"), "{text}");

    let choice: serde_json::Value = decode(&h.get("race-error/0").await.value);
    assert_eq!(choice["winner"], 0);
    assert_replay_completes(h.transport(), &registry, "race-error").await;
}

#[tokio::test]
async fn race_with_two_branches_settled_before_the_first_suspend_uses_sequence() {
    let h = Harness::new();
    let registry = registry_with("race-two-children");
    h.create_root("race-early", "race-two-children", i64::MAX)
        .await;
    h.create_child("race-early/1", "child-a", "race-early")
        .await;
    h.create_child("race-early/2", "child-b", "race-early")
        .await;
    h.promises
        .resolve("race-early/2", encoded("b"))
        .await
        .unwrap();
    h.promises
        .resolve("race-early/1", encoded("a"))
        .await
        .unwrap();

    h.run(&registry, "race-early").await.unwrap();
    let root = h.get("race-early").await;
    assert!(root.is_resolved(), "{}", root.state);
    assert_eq!(decode::<usize>(&root.value), 1);
    assert_replay_completes(h.transport(), &registry, "race-early").await;
}

#[tokio::test]
async fn race_uses_settlement_sequence_not_settlement_timestamps() {
    let h = Harness::new();
    let registry = registry_with("race-two-children");
    h.create_root("race-clock", "race-two-children", i64::MAX)
        .await;
    h.run(&registry, "race-clock").await.unwrap();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let later_clock = now + 10_000;
    let earlier_clock = now + 5_000;

    let response = h
        .send_at(
            "promise.settle",
            json!({
                "id": "race-clock/2",
                "state": "resolved",
                "value": encoded("b"),
            }),
            later_clock,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");
    let response = h
        .send_at(
            "promise.settle",
            json!({
                "id": "race-clock/1",
                "state": "resolved",
                "value": encoded("a"),
            }),
            earlier_clock,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    let first = h.get("race-clock/2").await;
    let second = h.get("race-clock/1").await;
    assert!(first.settlement_seq < second.settlement_seq);
    assert!(first.settled_at > second.settled_at);

    h.run(&registry, "race-clock").await.unwrap();
    let root = h.get("race-clock").await;
    assert!(root.is_resolved(), "{}", root.state);
    assert_eq!(decode::<usize>(&root.value), 1);
    assert_replay_completes(h.transport(), &registry, "race-clock").await;
}

#[tokio::test]
async fn race_rejects_a_child_branch_without_a_finite_timeout() {
    let h = Harness::new();
    let ctx = Context::new(
        "no-timeout",
        0,
        0,
        Arc::new(Default::default()),
        Arc::new(ChildIdSequencer::new()),
        Arc::new(Registry::new()),
        h.transport(),
        Arc::new(DependencyMap::new()),
    );

    let error = ctx
        .race(Race::new().step("child-a", vec![]))
        .await
        .expect_err("unbounded child must be rejected");
    assert!(matches!(error, ClientError::Terminal(_)), "{error:?}");

    let error = ctx
        .race(Race::new().external("approval"))
        .await
        .expect_err("unbounded external wait must be rejected");
    assert!(matches!(error, ClientError::Terminal(_)), "{error:?}");
}

#[tokio::test]
async fn race_requires_the_settlement_sequence_capability_before_creating_anything() {
    struct NoSettlementSequence {
        inner: Arc<LocalNetwork>,
    }

    #[async_trait]
    impl Network for NoSettlementSequence {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: Value = serde_json::from_str(&request_json)?;
            if request["kind"] == "engine.info" {
                return Ok(json!({
                    "kind": "engine.info",
                    "head": {
                        "corrId": request["head"]["corrId"],
                        "status": 200,
                        "version": VERSION,
                    },
                    "data": {
                        "protocolVersion": VERSION,
                        "engineVersion": "test",
                        "instanceId": "test",
                        "capabilities": [ENGINE_INFO_CAPABILITY],
                        "scope": ENGINE_INFO_SCOPE,
                    }
                })
                .to_string());
            }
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

        fn connection_state(&self) -> NetworkConnectionState {
            self.inner.connection_state()
        }
    }

    let inner = Arc::new(LocalNetwork::new());
    let transport = Arc::new(Transport::new(
        Arc::new(NoSettlementSequence { inner }),
        "test",
    ));
    let sequencer = Arc::new(ChildIdSequencer::new());
    let ctx = Context::new(
        "capability",
        0,
        0,
        Arc::new(Default::default()),
        sequencer.clone(),
        Arc::new(Registry::new()),
        transport,
        Arc::new(DependencyMap::new()),
    );

    let error = ctx
        .race(
            Race::new()
                .step("child-a", vec![])
                .timeout(Duration::from_secs(1)),
        )
        .await
        .expect_err("missing capability must fail");
    match error {
        ClientError::EngineIncompatible {
            missing_capabilities,
            ..
        } => {
            assert!(missing_capabilities.contains("promise.settlement_sequence.v1"));
        }
        other => panic!("expected EngineIncompatible, got {other:?}"),
    }
    assert_eq!(sequencer.position().await, 0, "no sequence may be claimed");
}

#[tokio::test]
async fn timed_wait_approval_before_the_deadline_wins_and_cleans_the_timer() {
    let h = Harness::new();
    let registry = registry_with("timed-wait");
    h.create_root("wait-before", "timed-wait", i64::MAX).await;

    h.run(&registry, "wait-before").await.unwrap();
    assert!(h.get("wait-before/0").await.is_pending());
    assert!(h.get("wait-before/1").await.is_pending());

    let response = h
        .send_at(
            "promise.settle",
            json!({
                "id": "approval",
                "state": "resolved",
                "value": encoded("yes"),
            }),
            3_999_999_999_999,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    h.run(&registry, "wait-before").await.unwrap();
    let root = h.get("wait-before").await;
    assert!(root.is_resolved(), "{}", root.state);
    let text: String = decode(&root.value);
    assert!(text.starts_with("ok:"), "{text}");
    assert!(h.get("wait-before/1").await.is_resolved(), "timer cleaned");

    let choice: serde_json::Value = decode(&h.get("wait-before/0").await.value);
    assert_eq!(choice["winner"], 0);
    let report = replay(h.transport(), &registry, "wait-before")
        .await
        .expect("replay");
    assert!(matches!(report.outcome, ReplayOutcome::Completed { .. }));
    assert_eq!(
        report
            .calls
            .iter()
            .map(|call| (call.kind, call.child_id.as_str(), call.seq))
            .collect::<Vec<_>>(),
        [
            (CallKind::Step, "wait-before/0", 0),
            (CallKind::External, "approval", 1),
            (CallKind::Sleep, "wait-before/1", 1),
        ]
    );
}

#[tokio::test]
async fn timed_wait_approval_after_the_deadline_loses() {
    let h = Harness::new();
    let registry = registry_with("timed-wait");
    h.create_root("wait-after", "timed-wait", i64::MAX).await;
    h.run(&registry, "wait-after").await.unwrap();

    let response = h
        .send_at(
            "promise.settle",
            json!({
                "id": "approval",
                "state": "resolved",
                "value": encoded("late"),
            }),
            4_000_000_000_001,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    h.run(&registry, "wait-after").await.unwrap();
    let root = h.get("wait-after").await;
    assert!(root.is_resolved(), "{}", root.state);
    let text: String = decode(&root.value);
    assert!(text.contains("timed out"), "{text}");

    let choice: serde_json::Value = decode(&h.get("wait-after/0").await.value);
    assert_eq!(choice["winner"], 1);
    assert_replay_completes(h.transport(), &registry, "wait-after").await;
}

#[tokio::test]
async fn timed_wait_times_out_when_approval_arrives_exactly_at_the_deadline() {
    let h = Harness::new();
    let registry = registry_with("timed-wait");
    h.create_root("wait-exact", "timed-wait", i64::MAX).await;
    h.run(&registry, "wait-exact").await.unwrap();

    let response = h
        .send_at(
            "promise.settle",
            json!({
                "id": "approval",
                "state": "resolved",
                "value": encoded("exact"),
            }),
            4_000_000_000_000,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    h.run(&registry, "wait-exact").await.unwrap();
    let root = h.get("wait-exact").await;
    assert!(root.is_resolved(), "{}", root.state);
    let text: String = decode(&root.value);
    assert!(text.contains("timed out"), "{text}");

    let choice: serde_json::Value = decode(&h.get("wait-exact/0").await.value);
    assert_eq!(choice["winner"], 1);
    assert_replay_completes(h.transport(), &registry, "wait-exact").await;
}

#[tokio::test]
async fn timed_wait_timeout_leaves_the_external_wait_pending() {
    let h = Harness::new();
    let registry = registry_with("timed-wait");
    h.create_root("wait-pending", "timed-wait", i64::MAX).await;
    h.run(&registry, "wait-pending").await.unwrap();

    let response = h
        .send_at(
            "promise.get",
            json!({ "id": "wait-pending" }),
            4_000_000_000_000,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    h.run(&registry, "wait-pending").await.unwrap();
    let root = h.get("wait-pending").await;
    assert!(root.is_resolved(), "{}", root.state);
    let text: String = decode(&root.value);
    assert!(text.contains("timed out"), "{text}");
    assert!(
        h.get("approval").await.is_pending(),
        "external is not settled"
    );
}

#[tokio::test]
async fn race_leaves_the_loser_running_after_the_parent_finishes() {
    let h = Harness::new();
    let registry = registry_with("race-two-children");
    h.create_root("race-loser", "race-two-children", i64::MAX)
        .await;
    h.run(&registry, "race-loser").await.unwrap();

    h.promises
        .resolve("race-loser/1", encoded("a"))
        .await
        .unwrap();
    h.run(&registry, "race-loser").await.unwrap();
    let root = h.get("race-loser").await;
    assert!(root.is_resolved(), "{}", root.state);
    assert_eq!(decode::<usize>(&root.value), 0);
    assert!(h.get("race-loser/2").await.is_pending());

    h.promises
        .resolve("race-loser/2", encoded("late"))
        .await
        .unwrap();
    let after = h.get("race-loser").await;
    assert_eq!(after.state, root.state);
    assert_eq!(after.value.data, root.value.data);
    let loser = h.get("race-loser/2").await;
    assert_eq!(decode::<String>(&loser.value), "late");
    assert_replay_completes(h.transport(), &registry, "race-loser").await;
}

struct FailChoiceSettleOnce {
    inner: Arc<LocalNetwork>,
    choice_id: String,
    fired: AtomicBool,
}

#[async_trait]
impl Network for FailChoiceSettleOnce {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Value = serde_json::from_str(&request_json)?;
        if request["kind"] == "promise.settle"
            && request["data"]["id"] == self.choice_id
            && !self.fired.swap(true, Ordering::SeqCst)
        {
            return Err(ClientError::NetworkError(anyhow::anyhow!(
                "injected worker crash"
            )));
        }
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

#[tokio::test]
async fn race_crash_before_the_choice_write_replays_the_same_winner() {
    let net = Arc::new(FailChoiceSettleOnce {
        inner: Arc::new(LocalNetwork::new()),
        choice_id: "race-crash/0".to_owned(),
        fired: AtomicBool::new(false),
    });
    let transport = Arc::new(Transport::new(net.clone(), "test"));
    let promises = PromiseClient::new(transport.clone());
    let registry = registry_with("race-two-children");
    let (_, _) = promises
        .create(
            CreateOptions::new("race-crash", i64::MAX)
                .tag("workflow:target", TARGET)
                .tag("workflow:fn", "race-two-children"),
        )
        .await
        .unwrap();

    let run = || async {
        let response = transport
            .send("task.get", json!({ "id": "race-crash" }))
            .await
            .unwrap();
        let version = response.data["task"]["version"].as_i64().unwrap() as i32;
        process_task(
            registry.clone(),
            transport.clone(),
            "race-crash",
            version,
            "pid",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    };

    run().await.unwrap();
    promises
        .resolve("race-crash/2", encoded("b"))
        .await
        .unwrap();
    promises
        .resolve("race-crash/1", encoded("a"))
        .await
        .unwrap();

    run().await.unwrap();
    assert!(
        promises.get("race-crash/0").await.unwrap().is_pending(),
        "the injected crash must happen before the choice settles"
    );

    run().await.unwrap();
    let root = promises.get("race-crash").await.unwrap();
    assert!(root.is_resolved(), "{}", root.state);
    assert_eq!(decode::<usize>(&root.value), 1);
    let choice: serde_json::Value = decode(&promises.get("race-crash/0").await.unwrap().value);
    assert_eq!(choice["winner"], 1);
    assert!(net.fired.load(Ordering::SeqCst));
}

async fn create_choice_before_the_race(h: &Harness, root: &str) {
    h.promises
        .create(
            CreateOptions::new(format!("{root}/0"), i64::MAX)
                .tag("workflow:fn", "durable-nats:race")
                .tag("workflow:branch", root),
        )
        .await
        .expect("create choice");
}

async fn record_choice(h: &Harness, root: &str, choice: Value) {
    h.promises
        .resolve(&format!("{root}/0"), encoded(choice))
        .await
        .expect("record choice");
}

#[tokio::test]
async fn race_refuses_a_recorded_choice_for_different_branches() {
    let h = Harness::new();
    let registry = registry_with("race-two-children");
    h.create_root("race-changed", "race-two-children", i64::MAX)
        .await;
    create_choice_before_the_race(&h, "race-changed").await;
    h.run(&registry, "race-changed").await.unwrap();
    h.promises
        .resolve("race-changed/1", encoded("a"))
        .await
        .unwrap();
    record_choice(
        &h,
        "race-changed",
        json!({
            "version": 1,
            "winner": 0,
            "promise_id": "race-changed/1",
            "branches": [
                { "kind": "child", "id": "race-changed/1", "function": "child-x" },
                { "kind": "child", "id": "race-changed/2", "function": "child-b" },
            ],
        }),
    )
    .await;

    h.run(&registry, "race-changed")
        .await
        .expect("terminal race choice mismatch settles the attempt");
    let root = h.get("race-changed").await;
    assert!(
        root.is_rejected(),
        "a choice recorded for other branches must reject the run, got {}",
        root.state
    );
    let reason = root.value.data.clone().unwrap_or_default();
    assert!(
        reason.contains("race choice does not match"),
        "unexpected terminal reason: {reason}"
    );
}

#[tokio::test]
async fn race_refuses_a_recorded_choice_with_an_out_of_range_winner() {
    let h = Harness::new();
    let registry = registry_with("race-two-children");
    h.create_root("race-range", "race-two-children", i64::MAX)
        .await;
    create_choice_before_the_race(&h, "race-range").await;
    h.run(&registry, "race-range").await.unwrap();
    h.promises
        .resolve("race-range/1", encoded("a"))
        .await
        .unwrap();
    record_choice(
        &h,
        "race-range",
        json!({
            "version": 1,
            "winner": 2,
            "promise_id": "race-range/3",
            "branches": [
                { "kind": "child", "id": "race-range/1", "function": "child-a" },
                { "kind": "child", "id": "race-range/2", "function": "child-b" },
            ],
        }),
    )
    .await;

    h.run(&registry, "race-range")
        .await
        .expect("terminal race choice mismatch settles the attempt");
    let root = h.get("race-range").await;
    assert!(
        root.is_rejected(),
        "an out-of-range recorded winner must reject the run, got {}",
        root.state
    );
    let reason = root.value.data.clone().unwrap_or_default();
    assert!(
        reason.contains("race choice does not match"),
        "unexpected terminal reason: {reason}"
    );
}

#[tokio::test]
async fn race_two_timers_due_in_one_dispatch_use_timeout_then_id_order() {
    let h = Harness::new();
    let registry = registry_with("timer-then-earlier-timer");
    h.create_root("race-timers", "timer-then-earlier-timer", i64::MAX)
        .await;
    h.run(&registry, "race-timers").await.unwrap();

    let response = h
        .send_at(
            "promise.get",
            json!({ "id": "race-timers" }),
            4_000_000_060_001,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    h.run(&registry, "race-timers").await.unwrap();
    let root = h.get("race-timers").await;
    assert!(root.is_resolved(), "{}", root.state);
    assert_eq!(decode::<usize>(&root.value), 1);
    assert_replay_completes(h.transport(), &registry, "race-timers").await;
}

#[tokio::test]
async fn race_two_timers_with_the_same_deadline_use_id_order() {
    let h = Harness::new();
    let registry = registry_with("two-timers");
    h.create_root("race-timers-tie", "two-timers", i64::MAX)
        .await;
    h.run(&registry, "race-timers-tie").await.unwrap();

    let response = h
        .send_at(
            "promise.get",
            json!({ "id": "race-timers-tie" }),
            4_000_000_000_000,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    h.run(&registry, "race-timers-tie").await.unwrap();
    let root = h.get("race-timers-tie").await;
    assert!(root.is_resolved(), "{}", root.state);
    assert_eq!(decode::<usize>(&root.value), 0);
    assert_replay_completes(h.transport(), &registry, "race-timers-tie").await;
}

#[tokio::test]
async fn race_root_deadline_during_a_race_leaves_the_root_timed_out() {
    let h = Harness::new();
    let registry = registry_with("race-two-children");
    h.create_root("race-root-timeout", "race-two-children", 4_000_000_000_000)
        .await;
    h.run(&registry, "race-root-timeout").await.unwrap();

    let response = h
        .send_at(
            "promise.get",
            json!({ "id": "race-root-timeout" }),
            4_000_000_000_000,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    let root = h.get("race-root-timeout").await;
    assert_eq!(root.state, "rejected_timedout");
    let task = h
        .transport
        .send("task.get", json!({ "id": "race-root-timeout" }))
        .await
        .unwrap();
    assert_eq!(task.data["task"]["state"], "fulfilled");

    h.promises
        .resolve("race-root-timeout/1", encoded("late-a"))
        .await
        .unwrap();
    h.promises
        .resolve("race-root-timeout/2", encoded("late-b"))
        .await
        .unwrap();
    let after = h.get("race-root-timeout").await;
    assert_eq!(after.state, root.state);
    assert_eq!(after.value.data, root.value.data);

    let report = replay(h.transport(), &registry, "race-root-timeout")
        .await
        .unwrap();
    assert!(
        !matches!(
            report.outcome,
            ReplayOutcome::Diverged { .. } | ReplayOutcome::NewEffect { .. }
        ),
        "{:?}",
        report.outcome
    );
}

#[tokio::test]
async fn repeated_replays_do_not_grow_the_race_journal() {
    let h = Harness::new();
    let registry = registry_with("timed-wait");
    h.create_root("wait-count", "timed-wait", i64::MAX).await;
    h.run(&registry, "wait-count").await.unwrap();
    h.send_at(
        "promise.settle",
        json!({
            "id": "approval",
            "state": "resolved",
            "value": encoded("yes"),
        }),
        3_999_999_999_999,
    )
    .await;
    h.run(&registry, "wait-count").await.unwrap();

    let tags = HashMap::from([("workflow:branch".to_owned(), "wait-count".to_owned())]);
    let before = h
        .promises
        .search(SearchOptions {
            tags: tags.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .promises
        .len();
    for _ in 0..3 {
        assert_replay_completes(h.transport(), &registry, "wait-count").await;
    }
    let after = h
        .promises
        .search(SearchOptions {
            tags,
            ..Default::default()
        })
        .await
        .unwrap()
        .promises
        .len();
    assert_eq!(before, after);
}

#[allow(dead_code)]
fn local_client_builds() {
    let _ = Client::local();
}
