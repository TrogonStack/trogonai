//! Live-engine acceptance for race and timed wait.
//!
//! Run with:
//!   DURABLE_NATS_LIVE_REQUIRED=1 DURABLE_NATS_E2E_BINARY=/path/to/durable-nats \
//!     cargo test --test race_live_test -- --ignored --test-threads=1

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use durable_nats_sdk::codec;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::context::{DependencyMap, Race};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{NatsNetwork, Network, NetworkConnectionState, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::recorded::EpochMillis;
use durable_nats_sdk::replay::{replay, ReplayOutcome};
use durable_nats_sdk::wire::{DurablePromise, Value as WireValue, VERSION};
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig};
use futures::{Stream, StreamExt};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

const GROUP: &str = "race-live";
const TARGET: &str = "nats://workers.race-live";

fn encoded(value: impl serde::Serialize) -> WireValue {
    codec::encode(&value).expect("encode")
}

fn decode<T: serde::de::DeserializeOwned>(value: &WireValue) -> T {
    codec::decode(value).expect("decode").expect("present")
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn register_race_two_children(registry: &mut Registry) {
    registry.register("race-two-children", |ctx, _args| async move {
        let outcome = ctx
            .race(
                Race::new()
                    .step("child-a", vec![])
                    .timeout(Duration::from_secs(300))
                    .step("child-b", vec![])
                    .timeout(Duration::from_secs(300)),
            )
            .await?;
        Ok(encoded(outcome.branch))
    });
}

fn register_error_catching_race(registry: &mut Registry) {
    registry.register("race-errors", |ctx, _args| async move {
        let outcome = ctx
            .race(
                Race::new()
                    .step("child-a", vec![])
                    .timeout(Duration::from_secs(300))
                    .step("child-b", vec![])
                    .timeout(Duration::from_secs(300)),
            )
            .await?;
        let text = match outcome.value {
            Ok(_) => format!("ok:branch-{}", outcome.branch),
            Err(error) => format!("error:branch-{}:{error}", outcome.branch),
        };
        Ok(encoded(text))
    });
}

fn register_timed_wait(registry: &mut Registry) {
    registry.register("timed-wait", |ctx, args| async move {
        let deadline: i64 = codec::decode(&args[0])?.unwrap_or_default();
        let result = ctx
            .timed_wait_until("approval", EpochMillis::new(deadline))
            .await;
        let text = match result {
            Ok(value) => format!(
                "ok:{}",
                String::from_utf8_lossy(value.data.as_deref().unwrap_or_default().as_bytes())
            ),
            Err(error) => format!("error:{error}"),
        };
        Ok(encoded(text))
    });
}

fn register_two_timers(registry: &mut Registry, first: i64, second: i64) {
    registry.register("two-timers", move |ctx, _args| {
        let first = first;
        let second = second;
        async move {
            let outcome = ctx
                .race(
                    Race::new()
                        .timer_until(EpochMillis::new(first))
                        .timer_until(EpochMillis::new(second)),
                )
                .await?;
            Ok(encoded(outcome.branch))
        }
    });
}

struct Live {
    live: LiveHarness,
    transport: Arc<Transport>,
    promises: PromiseClient,
    nats: NatsNetwork,
    group: String,
    worker: Option<tokio::task::JoinHandle<Result<()>>>,
    registry: Arc<Registry>,
}

impl Live {
    async fn start(registry: Registry) -> Option<Self> {
        Self::start_with_extra_args(registry, Vec::new()).await
    }

    async fn start_with_extra_args(registry: Registry, extra_args: Vec<String>) -> Option<Self> {
        let mut options = HarnessOptions::from_env();
        options.extra_args = extra_args;
        let mut live = Self::start_unstarted_with_options(registry, options).await?;
        let network: Arc<dyn Network> = Arc::new(ConnectNetwork::new(
            live.live.nats_url(),
            live.group.clone(),
            live.live.http_url(),
        ));
        live.start_worker(network, "race-live-pid");
        tokio::time::sleep(Duration::from_millis(500)).await;
        Some(live)
    }

    async fn start_unstarted(registry: Registry) -> Option<Self> {
        Self::start_unstarted_with_options(registry, HarnessOptions::from_env()).await
    }

    async fn start_unstarted_with_options(
        registry: Registry,
        options: HarnessOptions,
    ) -> Option<Self> {
        let live = LiveHarness::start_or_skip(options).await?;
        let nats_url = live.nats_url().to_owned();
        let http_url = live.http_url();
        let group = GROUP.to_owned();
        let network: Arc<dyn Network> =
            Arc::new(ConnectNetwork::new(&nats_url, group.clone(), &http_url));
        let transport = Arc::new(Transport::new(network, group.clone()));
        let nats = NatsNetwork::connect(&nats_url, group.clone())
            .await
            .expect("nats connect");
        Some(Self {
            live,
            promises: PromiseClient::new(transport.clone()),
            transport,
            nats,
            group,
            worker: None,
            registry: Arc::new(registry),
        })
    }

    fn start_worker(&mut self, network: Arc<dyn Network>, pid: &str) {
        let transport = Arc::new(Transport::new(network, self.group.clone()));
        let worker = Worker::new(
            WorkerConfig::new(self.live.nats_url(), self.group.clone(), pid, 30_000),
            (*self.registry).clone(),
            transport,
            Arc::new(DependencyMap::new()),
        );
        self.worker = Some(tokio::spawn(async move { worker.start().await }));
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

    async fn create_root_with_param(
        &self,
        id: &str,
        function: &str,
        timeout_at: i64,
        param: WireValue,
    ) -> DurablePromise {
        let (root, _) = self
            .promises
            .create(
                CreateOptions::new(id, timeout_at)
                    .param(param)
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

    async fn wait_promise(&self, id: &str) -> DurablePromise {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            match self.promises.get(id).await {
                Ok(promise) => return promise,
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => panic!("promise {id} did not appear: {error}"),
            }
        }
    }

    async fn wait_resolved(&self, id: &str) -> DurablePromise {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let promise = self.promises.get(id).await.expect("get root");
            if promise.is_settled() {
                return promise;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{id} did not settle: {}",
                promise.state
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // Requests carry no time of their own; only an explicit tick moves the
    // engine's work to a chosen instant.
    async fn debug_send(&self, kind: &str, data: Value, now: i64) -> Value {
        let tick = self
            .nats_send("debug.tick", json!({ "time": now }), now)
            .await;
        assert_eq!(tick["head"]["status"], 200, "{tick}");
        self.nats_send(kind, data, now).await
    }

    async fn nats_send(&self, kind: &str, data: Value, now: i64) -> Value {
        let request = json!({
            "kind": kind,
            "head": {
                "corrId": format!("debug-{kind}-{now}"),
                "version": VERSION,
                "workflow:origin": self.group,
            },
            "data": data,
        });
        let raw = self
            .nats
            .send(request.to_string())
            .await
            .expect("debug request");
        serde_json::from_str(&raw).expect("response json")
    }

    async fn callback_pairs(&self) -> Vec<(String, String)> {
        let request = json!({
            "kind": "debug.snap",
            "head": {
                "corrId": "debug-snap",
                "version": VERSION,
                "workflow:origin": self.group,
            },
            "data": {},
        });
        let raw = self
            .nats
            .send(request.to_string())
            .await
            .expect("debug snapshot");
        let response: Value = serde_json::from_str(&raw).expect("response json");
        assert_eq!(response["head"]["status"], 200, "{response}");
        response["data"]["callbacks"]
            .as_array()
            .expect("callbacks")
            .iter()
            .map(|callback| {
                (
                    callback["awaiter"].as_str().unwrap_or_default().to_owned(),
                    callback["awaited"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect()
    }

    async fn assert_replay_completed(&self, root: &str) {
        let report = replay(self.transport.clone(), &self.registry, root)
            .await
            .expect("replay");
        assert!(
            matches!(
                report.outcome,
                ReplayOutcome::Completed { .. } | ReplayOutcome::Failed { .. }
            ),
            "{:?}",
            report.outcome
        );
        assert!(
            !matches!(
                report.outcome,
                ReplayOutcome::Diverged { .. } | ReplayOutcome::NewEffect { .. }
            ),
            "{:?}",
            report.outcome
        );
    }

    async fn close(mut self) {
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
        let _ = self.live.close().await;
    }
}

async fn timer_registered(nats_url: &str, origin: &str, timer_id: &str) -> bool {
    let client = async_nats::connect(nats_url).await.expect("nats");
    let js = async_nats::jetstream::new(client);
    let stream = js.get_stream("WORKFLOW").await.expect("workflow stream");
    let subject = format!(
        "workflow.timeouts.promise.{}.{}",
        timeout_token(origin),
        timeout_token(timer_id)
    );
    stream
        .get_last_raw_message_by_subject(&subject)
        .await
        .is_ok()
}

fn timeout_token(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_race_uses_settlement_sequence_and_replays() -> anyhow::Result<()> {
    let mut registry = Registry::new();
    register_race_two_children(&mut registry);
    let Some(live) = Live::start(registry).await else {
        return Ok(());
    };

    live.create_root("live-race-order", "race-two-children", i64::MAX)
        .await;
    live.wait_promise("live-race-order/1").await;
    live.wait_promise("live-race-order/2").await;

    live.promises
        .resolve("live-race-order/2", encoded("b"))
        .await?;
    live.promises
        .resolve("live-race-order/1", encoded("a"))
        .await?;

    let root = live.wait_resolved("live-race-order").await;
    assert_eq!(decode::<usize>(&root.value), 1);
    let choice: Value = decode(&live.promises.get("live-race-order/0").await?.value);
    assert_eq!(choice["winner"], 1);
    assert_eq!(choice["promise_id"], "live-race-order/2");
    live.assert_replay_completed("live-race-order").await;

    live.close().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_race_with_two_branches_settled_before_the_parent_suspends_uses_sequence(
) -> anyhow::Result<()> {
    let mut registry = Registry::new();
    register_race_two_children(&mut registry);
    let Some(live) = Live::start(registry).await else {
        return Ok(());
    };

    live.create_child("live-race-early/1", "child-a", "live-race-early")
        .await;
    live.create_child("live-race-early/2", "child-b", "live-race-early")
        .await;
    live.promises
        .resolve("live-race-early/2", encoded("b"))
        .await?;
    live.promises
        .resolve("live-race-early/1", encoded("a"))
        .await?;
    live.create_root("live-race-early", "race-two-children", i64::MAX)
        .await;

    let root = live.wait_resolved("live-race-early").await;
    assert_eq!(decode::<usize>(&root.value), 1);
    live.assert_replay_completed("live-race-early").await;

    live.close().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_race_with_an_erroring_first_branch_returns_the_typed_rejection() -> anyhow::Result<()>
{
    let mut registry = Registry::new();
    register_error_catching_race(&mut registry);
    let Some(live) = Live::start(registry).await else {
        return Ok(());
    };

    live.create_root("live-race-error", "race-errors", i64::MAX)
        .await;
    live.wait_promise("live-race-error/1").await;
    live.wait_promise("live-race-error/2").await;
    live.promises
        .reject(
            "live-race-error/1",
            WireValue {
                headers: None,
                data: Some("denied".to_owned()),
            },
        )
        .await?;
    live.promises
        .resolve("live-race-error/2", encoded("b"))
        .await?;

    let root = live.wait_resolved("live-race-error").await;
    let text: String = decode(&root.value);
    assert!(text.contains("error:branch-0"), "{text}");
    assert!(text.contains("denied"), "{text}");
    let choice: Value = decode(&live.promises.get("live-race-error/0").await?.value);
    assert_eq!(choice["winner"], 0);
    live.assert_replay_completed("live-race-error").await;

    live.close().await;
    Ok(())
}

async fn run_timed_wait_case(
    test: &str,
    approval_offset_ms: i64,
    expect_timeout: bool,
) -> anyhow::Result<()> {
    let mut registry = Registry::new();
    register_timed_wait(&mut registry);
    let Some(live) = Live::start_with_extra_args(registry, vec!["--debug".to_owned()]).await else {
        return Ok(());
    };

    let deadline = now_ms() + 120_000;
    live.create_root_with_param(test, "timed-wait", i64::MAX, encoded(deadline))
        .await;
    live.wait_promise(&format!("{test}/1")).await;
    let response = live
        .debug_send(
            "promise.settle",
            json!({
                "id": "approval",
                "state": "resolved",
                "value": encoded("approval-value"),
            }),
            deadline + approval_offset_ms,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    let root = live.wait_resolved(test).await;
    let text: String = decode(&root.value);
    if expect_timeout {
        assert!(text.contains("timed out"), "{text}");
    } else {
        assert!(text.starts_with("ok:"), "{text}");
    }
    let choice: Value = decode(&live.promises.get(&format!("{test}/0")).await?.value);
    assert_eq!(choice["winner"], if expect_timeout { 1 } else { 0 });
    live.assert_replay_completed(test).await;

    live.close().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_timed_wait_approval_before_the_deadline_wins() -> anyhow::Result<()> {
    run_timed_wait_case("live-wait-before", -1, false).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_timed_wait_approval_after_the_deadline_loses() -> anyhow::Result<()> {
    run_timed_wait_case("live-wait-after", 1, true).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_timed_wait_approval_exactly_at_the_deadline_loses() -> anyhow::Result<()> {
    run_timed_wait_case("live-wait-exact", 0, true).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_race_loser_finishes_after_the_parent_without_changing_the_root() -> anyhow::Result<()>
{
    let mut registry = Registry::new();
    register_race_two_children(&mut registry);
    let Some(live) = Live::start(registry).await else {
        return Ok(());
    };

    let mut observer = live
        .nats
        .subscribe(&format!("workers.{}", live.group))
        .await?;
    live.create_root("live-race-loser", "race-two-children", i64::MAX)
        .await;
    live.wait_promise("live-race-loser/1").await;
    live.wait_promise("live-race-loser/2").await;
    live.promises
        .resolve("live-race-loser/1", encoded("a"))
        .await?;
    let root = live.wait_resolved("live-race-loser").await;
    assert_eq!(decode::<usize>(&root.value), 0);
    assert!(live.promises.get("live-race-loser/2").await?.is_pending());

    while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(100), observer.next()).await
    {
    }
    live.promises
        .resolve("live-race-loser/2", encoded("late"))
        .await?;
    tokio::time::sleep(Duration::from_millis(750)).await;
    let mut parent_notifications = 0;
    while let Ok(Some(payload)) =
        tokio::time::timeout(Duration::from_millis(100), observer.next()).await
    {
        let message: Value = serde_json::from_slice(&payload)?;
        if message["data"]["task"]["id"] == "live-race-loser" {
            parent_notifications += 1;
        }
    }
    assert_eq!(
        parent_notifications, 0,
        "a late loser must not wake the root"
    );

    let after = live.promises.get("live-race-loser").await?;
    assert_eq!(after.state, root.state);
    assert_eq!(after.value.data, root.value.data);
    assert_eq!(
        decode::<String>(&live.promises.get("live-race-loser/2").await?.value),
        "late"
    );
    live.assert_replay_completed("live-race-loser").await;

    live.close().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_timed_wait_purges_the_losing_timer_registration() -> anyhow::Result<()> {
    let mut registry = Registry::new();
    register_timed_wait(&mut registry);
    let Some(live) = Live::start_with_extra_args(registry, vec!["--debug".to_owned()]).await else {
        return Ok(());
    };

    let deadline = now_ms() + 120_000;
    live.create_root_with_param("live-wait-purge", "timed-wait", i64::MAX, encoded(deadline))
        .await;
    live.wait_promise("live-wait-purge/1").await;
    let nats_url = live.live.nats_url().to_owned();
    let mut registered = false;
    for _ in 0..100 {
        if timer_registered(&nats_url, &live.group, "live-wait-purge/1").await {
            registered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        registered,
        "timer registration must exist before the choice"
    );

    let response = live
        .debug_send(
            "promise.settle",
            json!({
                "id": "approval",
                "state": "resolved",
                "value": encoded("yes"),
            }),
            deadline - 1,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");
    live.wait_resolved("live-wait-purge").await;

    let mut purged = false;
    for _ in 0..100 {
        if !timer_registered(&nats_url, &live.group, "live-wait-purge/1").await {
            purged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(purged, "the losing SDK timer must be purged");
    assert!(live.promises.get("live-wait-purge/1").await?.is_resolved());
    let callbacks = live.callback_pairs().await;
    assert!(
        !callbacks
            .iter()
            .any(|(awaiter, _)| awaiter == "live-wait-purge"),
        "parent callback entries must be removed after the root settles: {callbacks:?}"
    );

    for _ in 0..3 {
        live.assert_replay_completed("live-wait-purge").await;
    }
    assert!(!timer_registered(&nats_url, &live.group, "live-wait-purge/1").await);

    live.close().await;
    Ok(())
}

struct FailChoiceSettleOnce {
    inner: Arc<NatsNetwork>,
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

    fn connection_state(&self) -> NetworkConnectionState {
        self.inner.connection_state()
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_race_crash_before_the_choice_write_replays_the_same_winner() -> anyhow::Result<()> {
    let mut registry = Registry::new();
    register_race_two_children(&mut registry);
    let Some(live) = Live::start_unstarted(registry).await else {
        return Ok(());
    };
    let registry = live.registry.clone();

    let failing = Arc::new(FailChoiceSettleOnce {
        inner: Arc::new(
            NatsNetwork::connect(live.live.nats_url(), live.group.clone())
                .await
                .expect("nats"),
        ),
        choice_id: "live-race-crash/0".to_owned(),
        fired: AtomicBool::new(false),
    });
    let worker_transport = Arc::new(Transport::new(failing.clone(), live.group.clone()));
    let worker = Worker::new(
        WorkerConfig::new(
            live.live.nats_url(),
            live.group.clone(),
            "crash-pid",
            30_000,
        ),
        (*registry).clone(),
        worker_transport,
        Arc::new(DependencyMap::new()),
    );
    let worker = tokio::spawn(async move { worker.start().await });
    tokio::time::sleep(Duration::from_millis(500)).await;

    live.create_root("live-race-crash", "race-two-children", i64::MAX)
        .await;
    live.wait_promise("live-race-crash/1").await;
    live.wait_promise("live-race-crash/2").await;
    live.promises
        .resolve("live-race-crash/2", encoded("b"))
        .await?;
    live.promises
        .resolve("live-race-crash/1", encoded("a"))
        .await?;

    let root = live.wait_resolved("live-race-crash").await;
    assert_eq!(decode::<usize>(&root.value), 1);
    assert!(failing.fired.load(Ordering::SeqCst));
    let choice: Value = decode(&live.promises.get("live-race-crash/0").await?.value);
    assert_eq!(choice["winner"], 1);
    live.assert_replay_completed("live-race-crash").await;

    worker.abort();
    live.close().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_race_two_timers_due_in_one_dispatch_is_deterministic() -> anyhow::Result<()> {
    let first = now_ms() + 180_000;
    let second = now_ms() + 60_000;
    let mut registry = Registry::new();
    register_two_timers(&mut registry, first, second);
    let Some(live) = Live::start_with_extra_args(registry, vec!["--debug".to_owned()]).await else {
        return Ok(());
    };

    live.create_root("live-two-timers", "two-timers", i64::MAX)
        .await;
    live.wait_promise("live-two-timers/1").await;
    live.wait_promise("live-two-timers/2").await;
    let response = live
        .debug_send("promise.get", json!({ "id": "live-two-timers" }), first + 1)
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    let root = live.wait_resolved("live-two-timers").await;
    assert_eq!(decode::<usize>(&root.value), 1);
    live.assert_replay_completed("live-two-timers").await;

    live.close().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_race_two_timers_with_the_same_deadline_use_id_order() -> anyhow::Result<()> {
    let deadline = now_ms() + 120_000;
    let mut registry = Registry::new();
    register_two_timers(&mut registry, deadline, deadline);
    let Some(live) = Live::start_with_extra_args(registry, vec!["--debug".to_owned()]).await else {
        return Ok(());
    };

    live.create_root("live-two-timers-tie", "two-timers", i64::MAX)
        .await;
    live.wait_promise("live-two-timers-tie/1").await;
    live.wait_promise("live-two-timers-tie/2").await;
    let response = live
        .debug_send(
            "promise.get",
            json!({ "id": "live-two-timers-tie" }),
            deadline,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    let root = live.wait_resolved("live-two-timers-tie").await;
    assert_eq!(decode::<usize>(&root.value), 0);
    live.assert_replay_completed("live-two-timers-tie").await;

    live.close().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn live_race_root_deadline_during_a_race_is_unchanged_by_late_children() -> anyhow::Result<()>
{
    let mut registry = Registry::new();
    register_race_two_children(&mut registry);
    let Some(live) = Live::start_with_extra_args(registry, vec!["--debug".to_owned()]).await else {
        return Ok(());
    };

    let deadline = now_ms() + 120_000;
    live.create_root("live-root-timeout", "race-two-children", deadline)
        .await;
    live.wait_promise("live-root-timeout/1").await;
    live.wait_promise("live-root-timeout/2").await;
    let response = live
        .debug_send(
            "promise.get",
            json!({ "id": "live-root-timeout" }),
            deadline,
        )
        .await;
    assert_eq!(response["head"]["status"], 200, "{response}");

    let root = live.wait_resolved("live-root-timeout").await;
    assert_eq!(root.state, "rejected_timedout");
    let task = live
        .transport
        .send("task.get", json!({ "id": "live-root-timeout" }))
        .await?;
    assert_eq!(task.data["task"]["state"], "fulfilled");

    live.promises
        .resolve("live-root-timeout/1", encoded("late-a"))
        .await?;
    live.promises
        .resolve("live-root-timeout/2", encoded("late-b"))
        .await?;
    let after = live.promises.get("live-root-timeout").await?;
    assert_eq!(after.state, root.state);
    assert_eq!(after.value.data, root.value.data);

    let report = replay(live.transport.clone(), &live.registry, "live-root-timeout").await?;
    assert!(
        !matches!(
            report.outcome,
            ReplayOutcome::Diverged { .. } | ReplayOutcome::NewEffect { .. }
        ),
        "{:?}",
        report.outcome
    );

    live.close().await;
    Ok(())
}
