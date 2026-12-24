//! Resource retention measurements for the Rust SDK.
//!
//! The offline workloads use the in-process `LocalNetwork` fake and manual
//! execute deliveries, matching the worker tests. The measured plateau is
//! pinned in `tests/fixtures/resource_bounds/plateau.json`.

#![allow(clippy::await_holding_lock)]

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::__test_resource_counters::{self, ProcessResourceCounts};
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::events::WorkerOperationalEvent;
use durable_nats_sdk::local_network::{LocalNetwork, LocalNetworkResourceCounts};
use durable_nats_sdk::network::{worker_subject, Network, NetworkConnectionState, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::schedules::{ScheduleClient, ScheduleCreateOptions};
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::WorkerResourceCounts;
use futures::Stream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Notify, Semaphore};

const GROUP: &str = "resource-bounds";
const CYCLES_N: usize = 4;
const CYCLES_2N: usize = 8;
const FIXTURE_PATH: &str = "tests/fixtures/resource_bounds/plateau.json";
const REGENERATE_HINT: &str =
    "If this change is intentional, remeasure and update tests/fixtures/resource_bounds/plateau.json with the RESOURCE_MEASURE lines.";

static TEST_SERIAL: Mutex<()> = Mutex::new(());

fn serial_test_guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn measure_only() -> bool {
    std::env::var_os("DURABLE_RESOURCE_BOUNDS_MEASURE").is_some()
}

#[derive(Clone)]
struct ResourceNetwork {
    inner: Arc<LocalNetwork>,
}

impl ResourceNetwork {
    fn new() -> Self {
        Self {
            inner: Arc::new(LocalNetwork::new()),
        }
    }

    async fn counts(&self) -> LocalNetworkResourceCounts {
        self.inner.__resource_counts_for_test_async().await
    }

    async fn publish_execute(&self, id: &str, version: i32) {
        let payload = serde_json::to_vec(&json!({
            "kind": "execute",
            "data": { "task": { "id": id, "version": version } }
        }))
        .unwrap();
        self.inner
            .__publish_for_test(&worker_subject(GROUP), payload)
            .await;
    }

    async fn drain_execute_queue(&self) -> usize {
        self.inner.__drain_execute_queue_for_test().await
    }

    async fn wait_for_subscription(&self) {
        for _ in 0..100_000 {
            if self.counts().await.live_subscriptions >= 1 {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("worker subscription did not become ready");
    }
}

#[async_trait]
impl Network for ResourceNetwork {
    async fn send(&self, request_json: String) -> durable_nats_sdk::error::Result<String> {
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> durable_nats_sdk::error::Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        NetworkConnectionState::Connected
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct NetworkSnapshot {
    subscription_subjects: usize,
    subscription_senders: usize,
    live_subscriptions: usize,
    queued_subscription_messages: usize,
    listener_addresses: usize,
    listener_keys: usize,
    callbacks: usize,
    promises: usize,
    tasks: usize,
    execute_queue: usize,
    schedules: usize,
    cron_handles: usize,
}

impl From<LocalNetworkResourceCounts> for NetworkSnapshot {
    fn from(counts: LocalNetworkResourceCounts) -> Self {
        Self {
            subscription_subjects: counts.subscription_subjects,
            subscription_senders: counts.subscription_senders,
            live_subscriptions: counts.live_subscriptions,
            queued_subscription_messages: counts.queued_subscription_messages,
            listener_addresses: counts.listener_addresses,
            listener_keys: counts.listener_keys,
            callbacks: counts.callbacks,
            promises: counts.promises,
            tasks: counts.tasks,
            execute_queue: counts.execute_queue,
            schedules: counts.schedules,
            cron_handles: counts.cron_handles,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct WorkerSnapshot {
    registry_failure_entries: usize,
    active_attempts: usize,
    probe_in_flight: bool,
    probe_stop_registered: bool,
    delivery_probe_registered: bool,
    request_outage_active: bool,
    request_outage_failure_entries: usize,
    delivery_outage_active: bool,
    delivery_outage_failure_entries: usize,
}

impl From<WorkerResourceCounts> for WorkerSnapshot {
    fn from(counts: WorkerResourceCounts) -> Self {
        Self {
            registry_failure_entries: counts.registry_failure_entries,
            active_attempts: counts.active_attempts,
            probe_in_flight: counts.probe_in_flight,
            probe_stop_registered: counts.probe_stop_registered,
            delivery_probe_registered: counts.delivery_probe_registered,
            request_outage_active: counts.request_outage_active,
            request_outage_failure_entries: counts.request_outage_failure_entries,
            delivery_outage_active: counts.delivery_outage_active,
            delivery_outage_failure_entries: counts.delivery_outage_failure_entries,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ProcessSnapshot {
    active_sleeps: usize,
    active_intervals: usize,
    active_timeouts: usize,
    timer_loops: usize,
    dispatcher_threads: usize,
    heartbeat_loops: usize,
    heartbeat_tasks: usize,
    heartbeat_warned_entries: usize,
    handler_tasks: usize,
    delivery_dedupe_entries: usize,
    suspension_entries: usize,
    ownership_dedupe_entries: usize,
    event_queue_entries: usize,
    tokio_alive_tasks: usize,
}

impl From<ProcessResourceCounts> for ProcessSnapshot {
    fn from(counts: ProcessResourceCounts) -> Self {
        Self {
            active_sleeps: counts.active_sleeps,
            active_intervals: counts.active_intervals,
            active_timeouts: counts.active_timeouts,
            timer_loops: counts.timer_loops,
            dispatcher_threads: counts.dispatcher_threads,
            heartbeat_loops: counts.heartbeat_loops,
            heartbeat_tasks: counts.heartbeat_tasks,
            heartbeat_warned_entries: counts.heartbeat_warned_entries,
            handler_tasks: counts.handler_tasks,
            delivery_dedupe_entries: counts.delivery_dedupe_entries,
            suspension_entries: counts.suspension_entries,
            ownership_dedupe_entries: counts.ownership_dedupe_entries,
            event_queue_entries: counts.event_queue_entries,
            tokio_alive_tasks: tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Snapshot {
    network: NetworkSnapshot,
    worker: WorkerSnapshot,
    process: ProcessSnapshot,
    network_arc_strong: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SdkView {
    subscription_subjects: usize,
    subscription_senders: usize,
    live_subscriptions: usize,
    queued_subscription_messages: usize,
    cron_handles: usize,
    worker: WorkerSnapshot,
    process: ProcessSnapshot,
    network_arc_strong: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QuiescentView {
    sdk: SdkView,
    listener_addresses: usize,
    listener_keys: usize,
    callbacks: usize,
    execute_queue: usize,
}

impl Snapshot {
    fn sdk_view(&self) -> SdkView {
        SdkView {
            subscription_subjects: self.network.subscription_subjects,
            subscription_senders: self.network.subscription_senders,
            live_subscriptions: self.network.live_subscriptions,
            queued_subscription_messages: self.network.queued_subscription_messages,
            cron_handles: self.network.cron_handles,
            worker: self.worker.clone(),
            process: self.process.clone(),
            network_arc_strong: self.network_arc_strong,
        }
    }

    fn quiescent_view(&self) -> QuiescentView {
        QuiescentView {
            sdk: self.sdk_view(),
            listener_addresses: self.network.listener_addresses,
            listener_keys: self.network.listener_keys,
            callbacks: self.network.callbacks,
            execute_queue: self.network.execute_queue,
        }
    }
}

async fn snapshot(
    network: &Arc<ResourceNetwork>,
    client: &Client,
    network_arc_strong: usize,
) -> Snapshot {
    Snapshot {
        network: network.counts().await.into(),
        worker: client.__resource_counts_for_test().into(),
        process: __test_resource_counters::snapshot().into(),
        network_arc_strong,
    }
}

fn measure(label: &str, snapshot: &Snapshot) {
    eprintln!(
        "RESOURCE_MEASURE {label} {}
        ",
        serde_json::to_string(snapshot).unwrap()
    );
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH)
}

fn load_fixture<T: for<'de> Deserialize<'de>>(name: &str) -> Option<T> {
    if measure_only() {
        return None;
    }
    let bytes = std::fs::read(fixture_path())
        .unwrap_or_else(|error| panic!("cannot read {FIXTURE_PATH}: {error}. {REGENERATE_HINT}"));
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| panic!("cannot parse {FIXTURE_PATH}: {error}. {REGENERATE_HINT}"));
    Some(
        serde_json::from_value(value[name].clone()).unwrap_or_else(|error| {
            panic!("cannot parse fixture section {name}: {error}. {REGENERATE_HINT}")
        }),
    )
}

macro_rules! assert_fixture {
    ($actual:expr, $fixture:expr, $message:expr) => {
        if let Some(expected) = $fixture {
            assert_eq!(&$actual, expected, $message);
        }
    };
}

async fn wait_for_state(transport: &Arc<Transport>, id: &str, state: &str) -> i32 {
    for _ in 0..100_000 {
        let response = transport
            .send("task.get", json!({ "id": id }))
            .await
            .expect("task.get");
        if let Some(task) = response.data.get("task") {
            if task["state"].as_str() == Some(state) {
                return task["version"].as_i64().unwrap() as i32;
            }
        }
        tokio::task::yield_now().await;
    }
    panic!("task {id} did not reach state {state}");
}

async fn wait_for_listener_addresses(network: &ResourceNetwork, expected: usize) {
    for _ in 0..100_000 {
        if network.counts().await.listener_addresses >= expected {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!(
        "listener addresses did not reach {expected}: {}",
        network.counts().await.listener_addresses
    );
}

fn text(value: impl serde::Serialize) -> Value {
    codec::encode(&value).unwrap()
}

fn make_client(network: Arc<ResourceNetwork>) -> Client {
    Client::with_network(
        ClientConfig::new("nats://unused", "http://unused")
            .group(GROUP)
            .pid("resource-bounds-worker")
            .ttl(3_600_000),
        network,
    )
}

fn register_workflow(client: &mut Client) {
    client.register("child", |ctx, _args| async move {
        ctx.sleep(Duration::from_millis(20)).await?;
        Ok(Value::default())
    });
    client.register("workflow", |ctx, _args| async move {
        ctx.step("child", vec![]).await?;
        Ok(text("done"))
    });
}

async fn run_suspend_resume_cycle(
    client: &Client,
    network: &Arc<ResourceNetwork>,
    transport: &Arc<Transport>,
    id: &str,
) {
    let handle = client
        .workflows()
        .start(id, "workflow", &json!({}))
        .await
        .expect("start workflow");
    let waiter = tokio::spawn(async move { handle.await_result().await });

    network.publish_execute(id, 0).await;
    wait_for_state(transport, id, "suspended").await;

    tokio::time::sleep(Duration::from_millis(30)).await;
    let _ = PromiseClient::new(transport.clone()).get(id).await;
    let version = wait_for_state(transport, id, "pending").await;
    network.drain_execute_queue().await;
    network.publish_execute(id, version).await;

    let result = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("waiter timed out")
        .expect("waiter task")
        .expect("await_result");
    let decoded: Option<String> = codec::decode(&result).expect("decode");
    assert_eq!(decoded.as_deref(), Some("done"));
    wait_for_state(transport, id, "fulfilled").await;
    network.drain_execute_queue().await;
}

async fn start_worker(client: Arc<Client>, shutdown: Arc<Notify>) -> tokio::task::JoinHandle<()> {
    let task = tokio::spawn(async move {
        client
            .start_until(async move { shutdown.notified().await })
            .await
            .expect("worker stopped");
    });
    task
}

async fn stop_worker(shutdown: &Arc<Notify>, task: tokio::task::JoinHandle<()>) {
    shutdown.notify_one();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("worker stop timed out")
        .expect("worker task");
}

async fn wait_for_runtime_tasks(expected: usize) {
    let settled = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks()
                == expected
            {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        settled.is_ok(),
        "runtime task count did not become {expected}: {}",
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    );
}

async fn wait_for_cancelled_wait_teardown(network: &ResourceNetwork) {
    let settled = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let counts = network.counts().await;
            let process = __test_resource_counters::snapshot();
            if counts.live_subscriptions == 0
                && counts.subscription_subjects == 0
                && process.active_sleeps == 0
                && process.active_timeouts == 0
                && process.timer_loops == 0
            {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        settled.is_ok(),
        "cancelled wait did not release resources: network={:?}, process={:?}",
        network.counts().await,
        __test_resource_counters::snapshot()
    );
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SuspendResumeFixture {
    cycles_n: usize,
    cycles_2n: usize,
    start: Snapshot,
    after_n: Snapshot,
    after_2n: Snapshot,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn suspend_resume_plateau_is_independent_of_finished_cycles() {
    let _serial = serial_test_guard();
    let fixture: Option<SuspendResumeFixture> = load_fixture("suspend_resume");
    let network = Arc::new(ResourceNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), GROUP));
    let mut client =
        make_client(network.clone()).with_operational_events(|_: &WorkerOperationalEvent| {});
    register_workflow(&mut client);
    let client = Arc::new(client);

    let start = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("suspend_resume start", &start);
    assert_fixture!(
        start,
        fixture.as_ref().map(|f| &f.start),
        "start snapshot. {REGENERATE_HINT}"
    );

    let shutdown = Arc::new(Notify::new());
    let worker = start_worker(client.clone(), shutdown.clone()).await;
    network.wait_for_subscription().await;

    for index in 0..CYCLES_N {
        run_suspend_resume_cycle(&client, &network, &transport, &format!("suspend-n-{index}"))
            .await;
    }
    let after_n = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("suspend_resume after_n", &after_n);
    assert_fixture!(
        after_n,
        fixture.as_ref().map(|f| &f.after_n),
        "after N snapshot. {REGENERATE_HINT}"
    );

    for index in 0..(CYCLES_2N - CYCLES_N) {
        run_suspend_resume_cycle(
            &client,
            &network,
            &transport,
            &format!("suspend-2n-{index}"),
        )
        .await;
    }
    let after_2n = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("suspend_resume after_2n", &after_2n);
    assert_fixture!(
        after_2n,
        fixture.as_ref().map(|f| &f.after_2n),
        "after 2N snapshot. {REGENERATE_HINT}"
    );
    assert_eq!(
        after_n.sdk_view(),
        after_2n.sdk_view(),
        "N and 2N must plateau"
    );

    stop_worker(&shutdown, worker).await;
    let stopped = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("suspend_resume stopped", &stopped);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AbandonedWaitsFixture {
    waits_n: usize,
    waits_2n: usize,
    after_waits_n: Snapshot,
    after_waits_2n: Snapshot,
    after_completion_n: Snapshot,
    after_completion_2n: Snapshot,
    after_close: Snapshot,
}

async fn abandon_wait_with_deadline(
    network: &Arc<ResourceNetwork>,
    promises: &PromiseClient,
    id: &str,
    expected_addresses: usize,
) {
    let (_, handle) = promises
        .create(CreateOptions::new(id, i64::MAX).tag("workflow:external", "true"))
        .await
        .expect("create external promise");
    let waiter = tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_millis(10), handle.await_result()).await;
    });
    wait_for_listener_addresses(network, expected_addresses).await;
    let _ = waiter.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abandoned_result_waits_leave_nothing_after_completion() {
    let _serial = serial_test_guard();
    let fixture: Option<AbandonedWaitsFixture> = load_fixture("abandoned_waits");
    let network = Arc::new(ResourceNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), GROUP));
    let promises = PromiseClient::new(transport.clone());
    let client = make_client(network.clone());

    for index in 0..CYCLES_N {
        abandon_wait_with_deadline(
            &network,
            &promises,
            &format!("abandoned-n-{index}"),
            index + 1,
        )
        .await;
    }
    let after_waits_n = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("abandoned after_waits_n", &after_waits_n);
    assert_fixture!(
        after_waits_n,
        fixture.as_ref().map(|f| &f.after_waits_n),
        "after N waits. {REGENERATE_HINT}"
    );

    for index in 0..CYCLES_N {
        promises
            .resolve(&format!("abandoned-n-{index}"), Value::default())
            .await
            .expect("settle abandoned promise");
    }
    let after_completion_n = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("abandoned after_completion_n", &after_completion_n);
    assert_fixture!(
        after_completion_n,
        fixture.as_ref().map(|f| &f.after_completion_n),
        "after N completion. {REGENERATE_HINT}"
    );

    for index in 0..CYCLES_2N {
        abandon_wait_with_deadline(
            &network,
            &promises,
            &format!("abandoned-2n-{index}"),
            index + 1,
        )
        .await;
    }
    let after_waits_2n = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("abandoned after_waits_2n", &after_waits_2n);
    assert_fixture!(
        after_waits_2n,
        fixture.as_ref().map(|f| &f.after_waits_2n),
        "after 2N waits. {REGENERATE_HINT}"
    );

    for index in 0..CYCLES_2N {
        promises
            .resolve(&format!("abandoned-2n-{index}"), Value::default())
            .await
            .expect("settle abandoned promise");
    }
    let after_completion_2n = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("abandoned after_completion_2n", &after_completion_2n);
    assert_fixture!(
        after_completion_2n,
        fixture.as_ref().map(|f| &f.after_completion_2n),
        "after 2N completion. {REGENERATE_HINT}"
    );
    assert_eq!(
        after_waits_n.sdk_view(),
        after_waits_2n.sdk_view(),
        "abandoned waits must not leave per-process resources"
    );
    assert_eq!(
        after_completion_n.quiescent_view(),
        after_completion_2n.quiescent_view(),
        "completion must not depend on the number of waits"
    );

    drop(client);
    let after_close = Snapshot {
        network_arc_strong: Arc::strong_count(&network),
        ..after_completion_2n.clone()
    };
    measure("abandoned after_close", &after_close);
    assert_fixture!(
        after_close,
        fixture.as_ref().map(|f| &f.after_close),
        "after close. {REGENERATE_HINT}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_result_wait_releases_tasks_before_returning() {
    let _serial = serial_test_guard();
    let network = Arc::new(ResourceNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), GROUP));
    let promises = PromiseClient::new(transport.clone());
    let (_, handle) = promises
        .create(CreateOptions::new("cancelled-wait", i64::MAX).tag("workflow:external", "true"))
        .await
        .expect("create external promise");
    let waiter = tokio::spawn(handle.await_result());
    wait_for_listener_addresses(&network, 1).await;
    assert_eq!(
        __test_resource_counters::snapshot().active_timeouts,
        1,
        "the result wait budget timer must be observable"
    );
    waiter.abort();
    let _ = waiter.await;
    wait_for_cancelled_wait_teardown(&network).await;

    let counts = network.counts().await;
    assert_eq!(counts.live_subscriptions, 0);
    assert_eq!(counts.subscription_subjects, 0);
    assert_eq!(counts.listener_addresses, 1);
    let process = __test_resource_counters::snapshot();
    assert_eq!(process.active_sleeps, 0);
    assert_eq!(process.active_timeouts, 0);
    assert_eq!(process.timer_loops, 0);

    promises
        .resolve("cancelled-wait", Value::default())
        .await
        .expect("settle");
    assert_eq!(network.counts().await.listener_addresses, 0);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorkerStopFixture {
    start: Snapshot,
    busy: Snapshot,
    after_stop: Snapshot,
    network_arc_after_stop: usize,
    network_arc_after_drop: usize,
    replacement_start: Snapshot,
    replacement_after_stop: Snapshot,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_worker_stop_leaves_no_worker_resources() {
    let _serial = serial_test_guard();
    let fixture: Option<WorkerStopFixture> = load_fixture("worker_stop");
    let network = Arc::new(ResourceNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), GROUP));
    let release = Arc::new(Semaphore::new(0));
    let started = Arc::new(Notify::new());

    let mut client = make_client(network.clone());
    client = client.max_concurrency(1).expect("max concurrency");
    client.register("slow", {
        let release = release.clone();
        let started = started.clone();
        move |_ctx, _args| {
            let release = release.clone();
            let started = started.clone();
            async move {
                started.notify_one();
                release.acquire().await.expect("semaphore").forget();
                Ok(Value::default())
            }
        }
    });
    let client = Arc::new(client);
    let promises = PromiseClient::new(transport.clone());
    for index in 0..4 {
        promises
            .create(
                CreateOptions::new(format!("busy-{index}"), i64::MAX)
                    .tag(
                        "workflow:target",
                        format!("nats://{}", worker_subject(GROUP)),
                    )
                    .tag("workflow:fn", "slow"),
            )
            .await
            .expect("create busy task");
    }

    let start = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("worker_stop start", &start);
    assert_fixture!(
        start,
        fixture.as_ref().map(|f| &f.start),
        "start snapshot. {REGENERATE_HINT}"
    );

    let shutdown = Arc::new(Notify::new());
    let worker = start_worker(client.clone(), shutdown.clone()).await;
    network.wait_for_subscription().await;

    network.publish_execute("busy-0", 0).await;
    started.notified().await;
    network.publish_execute("busy-1", 0).await;
    network.publish_execute("busy-2", 0).await;
    for _ in 0..100_000 {
        let process = __test_resource_counters::snapshot();
        if process.handler_tasks >= 3
            && process.active_sleeps == 1
            && network.counts().await.queued_subscription_messages == 0
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    wait_for_runtime_tasks(6).await;
    let busy = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("worker_stop busy", &busy);
    assert_fixture!(
        busy,
        fixture.as_ref().map(|f| &f.busy),
        "busy snapshot. {REGENERATE_HINT}"
    );

    network.publish_execute("busy-3", 0).await;
    shutdown.notify_one();
    release.add_permits(4);
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .expect("worker stop timed out")
        .expect("worker task");
    wait_for_runtime_tasks(0).await;
    let after_stop = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("worker_stop after_stop", &after_stop);
    assert_fixture!(
        after_stop,
        fixture.as_ref().map(|f| &f.after_stop),
        "after stop snapshot. {REGENERATE_HINT}"
    );
    let network_arc_after_stop = Arc::strong_count(&network);
    measure(
        "worker_stop network_arc_after_stop",
        &Snapshot {
            network_arc_strong: network_arc_after_stop,
            ..after_stop.clone()
        },
    );
    if let Some(expected) = &fixture {
        assert_eq!(network_arc_after_stop, expected.network_arc_after_stop);
    }

    drop(client);
    let network_arc_after_drop = Arc::strong_count(&network);
    measure(
        "worker_stop network_arc_after_drop",
        &Snapshot {
            network_arc_strong: network_arc_after_drop,
            ..after_stop.clone()
        },
    );
    if let Some(expected) = &fixture {
        assert_eq!(network_arc_after_drop, expected.network_arc_after_drop);
    }

    let mut replacement = make_client(network.clone());
    replacement.register("slow", |_ctx, _args| async move { Ok(Value::default()) });
    let replacement = Arc::new(replacement);
    let replacement_start = snapshot(&network, &replacement, Arc::strong_count(&network)).await;
    measure("worker_stop replacement_start", &replacement_start);
    assert_fixture!(
        replacement_start,
        fixture.as_ref().map(|f| &f.replacement_start),
        "replacement start. {REGENERATE_HINT}"
    );

    let shutdown = Arc::new(Notify::new());
    let worker = start_worker(replacement.clone(), shutdown.clone()).await;
    network.wait_for_subscription().await;
    stop_worker(&shutdown, worker).await;
    wait_for_runtime_tasks(0).await;
    let replacement_after_stop =
        snapshot(&network, &replacement, Arc::strong_count(&network)).await;
    measure(
        "worker_stop replacement_after_stop",
        &replacement_after_stop,
    );
    assert_fixture!(
        replacement_after_stop,
        fixture.as_ref().map(|f| &f.replacement_after_stop),
        "replacement after stop. {REGENERATE_HINT}"
    );
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClientCloseFixture {
    after_workloads: Snapshot,
    after_close: Snapshot,
    network_arc_after_drop: usize,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_close_releases_network_and_process_resources() {
    let _serial = serial_test_guard();
    let fixture: Option<ClientCloseFixture> = load_fixture("client_close");
    let network = Arc::new(ResourceNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), GROUP));
    let mut client = make_client(network.clone());
    register_workflow(&mut client);
    let client = Arc::new(client);

    let shutdown = Arc::new(Notify::new());
    let worker = start_worker(client.clone(), shutdown.clone()).await;
    network.wait_for_subscription().await;
    run_suspend_resume_cycle(&client, &network, &transport, "close-cycle").await;
    let promises = PromiseClient::new(transport.clone());
    abandon_wait_with_deadline(&network, &promises, "close-abandoned", 1).await;
    promises
        .resolve("close-abandoned", Value::default())
        .await
        .expect("settle abandoned");
    stop_worker(&shutdown, worker).await;
    wait_for_runtime_tasks(0).await;

    let after_workloads = snapshot(&network, &client, Arc::strong_count(&network)).await;
    measure("client_close after_workloads", &after_workloads);
    assert_fixture!(
        after_workloads,
        fixture.as_ref().map(|f| &f.after_workloads),
        "after workloads. {REGENERATE_HINT}"
    );

    drop(client);
    drop(transport);
    let network_arc_after_drop = Arc::strong_count(&network);
    let after_close = Snapshot {
        network_arc_strong: network_arc_after_drop,
        ..after_workloads.clone()
    };
    measure("client_close after_close", &after_close);
    assert_fixture!(
        after_close,
        fixture.as_ref().map(|f| &f.after_close),
        "after close. {REGENERATE_HINT}"
    );
    if let Some(expected) = &fixture {
        assert_eq!(network_arc_after_drop, expected.network_arc_after_drop);
    }
}

#[test]
fn fixture_sections_are_present() {
    let _ = fixture_path();
}

#[test]
fn test_only_counters_observe_entries_and_cleanup() {
    let _serial = serial_test_guard();

    let (before, after) = __test_resource_counters::exercise_suspension_counter();
    assert_eq!((before, after), (3, 0));

    let (before, after) = __test_resource_counters::exercise_ownership_dedupe_counter();
    assert_eq!((before, after), (3, 0));

    let (before, after) = __test_resource_counters::exercise_event_queue_counter();
    assert_eq!((before, after), (3, 0));

    assert_eq!(
        __test_resource_counters::exercise_warned_ownership_counter(),
        3
    );
}

#[tokio::test]
async fn subscription_queue_counter_observes_pending_messages() {
    let _serial = serial_test_guard();
    let network = ResourceNetwork::new();
    let stream = network.inner.subscribe("queued").await.unwrap();
    network
        .inner
        .__publish_for_test("queued", vec![1, 2, 3])
        .await;
    assert_eq!(network.counts().await.queued_subscription_messages, 1);
    drop(stream);
    assert_eq!(network.counts().await.queued_subscription_messages, 0);
    assert_eq!(network.counts().await.subscription_subjects, 0);
}

#[tokio::test]
async fn schedule_counters_observe_cron_lifecycle() {
    let _serial = serial_test_guard();
    let network = Arc::new(ResourceNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), GROUP));
    let schedules = ScheduleClient::new(transport);
    schedules
        .create(ScheduleCreateOptions::new(
            "schedule-1",
            "0 * * * *",
            "scheduled-{ts}",
            i64::MAX,
        ))
        .await
        .expect("create schedule");
    assert_eq!(network.counts().await.schedules, 1);
    assert_eq!(network.counts().await.cron_handles, 1);

    schedules
        .delete("schedule-1")
        .await
        .expect("delete schedule");
    assert_eq!(network.counts().await.schedules, 0);
    assert_eq!(network.counts().await.cron_handles, 0);
}

#[tokio::test]
async fn callback_counter_observes_suspended_parent() {
    let _serial = serial_test_guard();
    let network = Arc::new(ResourceNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), GROUP));
    let promises = PromiseClient::new(transport.clone());

    promises
        .create(CreateOptions::new("callback-child", i64::MAX).tag("workflow:external", "true"))
        .await
        .expect("create child");
    promises
        .create(
            CreateOptions::new("callback-root", i64::MAX)
                .tag(
                    "workflow:target",
                    format!("nats://{}", worker_subject(GROUP)),
                )
                .tag("workflow:fn", "workflow"),
        )
        .await
        .expect("create root");

    let acquired = transport
        .send(
            "task.acquire",
            json!({ "id": "callback-root", "version": 0, "pid": "test", "ttl": 30_000 }),
        )
        .await
        .expect("acquire");
    let version = acquired.data["task"]["version"].as_i64().unwrap();
    transport
        .send(
            "task.suspend",
            json!({
                "id": "callback-root",
                "version": version,
                "actions": [{ "data": { "awaited": "callback-child" } }],
            }),
        )
        .await
        .expect("suspend");

    assert_eq!(network.counts().await.callbacks, 1);
    promises
        .resolve("callback-child", Value::default())
        .await
        .expect("settle child");
    assert_eq!(network.counts().await.callbacks, 0);
}
