//! Live parked-work proof for unreadable inputs, absent worker registrations,
//! and delivery-cap quarantine.
//!
//! Run with Docker:
//! `mise exec -- cargo test --locked --test repair_parked_test -- --ignored --test-threads=1`

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_nats::jetstream::kv::Store;
use async_nats::{HeaderMap, Subscriber};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures::StreamExt;
use serde_json::{json, Value};
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::{ContainerAsync, GenericImage, ImageExt};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use trogon_nats::test_support::{published_port, start_tied};

const BINARY: &str = env!("CARGO_BIN_EXE_durable-nats");
const WORKER_SUBJECT: &str = "workers.parked";
const WORKER_TARGET: &str = "nats://workers.parked";
const ADVISORIES: &str = "$JS.EVENT.ADVISORY.CONSUMER.MAX_DELIVERIES.>";

static TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

fn test_lock() -> &'static tokio::sync::Mutex<()> {
    TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct TestBroker {
    nats_url: String,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    kv: Store,
    shutdown: watch::Sender<bool>,
    server: Option<JoinHandle<()>>,
    _container: Option<ContainerAsync<GenericImage>>,
}

impl TestBroker {
    async fn start(&mut self, max_deliver: Option<i64>, retry_ttl: i64) {
        let (shutdown, server) =
            spawn_server(&self.nc, &self.js, &self.nats_url, max_deliver, retry_ttl);
        self.shutdown = shutdown;
        self.server = Some(server);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    async fn stop(&mut self) -> anyhow::Result<()> {
        let _ = self.shutdown.send(false);
        if let Some(server) = self.server.take() {
            tokio::time::timeout(Duration::from_secs(10), server)
                .await
                .map_err(|_| anyhow::anyhow!("engine did not stop"))??;
        }
        Ok(())
    }
}

impl Drop for TestBroker {
    fn drop(&mut self) {
        let _ = self.shutdown.send(false);
        if let Some(server) = self.server.take() {
            server.abort();
        }
    }
}

fn spawn_server(
    nc: &async_nats::Client,
    js: &async_nats::jetstream::Context,
    nats_url: &str,
    max_deliver: Option<i64>,
    retry_ttl: i64,
) -> (watch::Sender<bool>, JoinHandle<()>) {
    let (shutdown, shutdown_rx) = watch::channel(true);
    let nc = nc.clone();
    let js = js.clone();
    let nats_url = nats_url.to_owned();
    let handle = tokio::spawn(async move {
        let result = durable_nats::server::serve_with_debug_flag_and_max_deliver(
            shutdown_rx,
            nc,
            js,
            nats_url,
            retry_ttl,
            1,
            vec![],
            false,
            durable_nats::debug::DebugMode::default(),
            None,
            max_deliver,
        )
        .await;
        if let Err(error) = result {
            eprintln!("parked-work test server stopped: {error}");
        }
    });
    (shutdown, handle)
}

async fn broker(max_deliver: Option<i64>, retry_ttl: i64) -> anyhow::Result<TestBroker> {
    let (nats_url, container) = if let Ok(url) = std::env::var("DURABLE_REPAIR_NATS_URL") {
        (url, None)
    } else {
        let container = start_tied(|| {
            GenericImage::new("nats", "2.14.6")
                .with_exposed_port(4222.tcp())
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_cmd(["-js"])
        })
        .await?;
        let port = published_port(&container, 4222).await;
        (format!("nats://127.0.0.1:{port}"), Some(container))
    };
    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let (shutdown, server) = spawn_server(&nc, &js, &nats_url, max_deliver, retry_ttl);
    tokio::time::sleep(Duration::from_millis(300)).await;
    Ok(TestBroker {
        nats_url,
        nc,
        js,
        kv,
        shutdown,
        server: Some(server),
        _container: container,
    })
}

fn envelope(origin: &str, kind: &str, data: Value) -> Value {
    json!({
        "kind": kind,
        "head": {
            "corrId": durable_nats::protocol::new_corr_id(),
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": origin,
        },
        "data": data,
    })
}

fn encoded(value: &Value) -> String {
    STANDARD.encode(serde_json::to_vec(value).expect("test value serializes"))
}

fn promise_create(origin: &str, id: &str, function: &str, param: Value, timeout_at: i64) -> Value {
    envelope(
        origin,
        "promise.create",
        json!({
            "id": id,
            "timeoutAt": timeout_at,
            "param": {"data": encoded(&param)},
            "tags": {
                "workflow:fn": function,
                "workflow:target": WORKER_TARGET,
            },
        }),
    )
}

fn child_create(root: &str, child: &str, timeout_at: i64) -> Value {
    json!({
        "kind": "promise.create",
        "data": {
            "id": child,
            "timeoutAt": timeout_at,
            "param": {"data": encoded(&json!({"effect": "charge"}))},
            "tags": {
                "workflow:fn": "charge",
                "workflow:target": WORKER_TARGET,
                "workflow:parent": root,
                "workflow:branch": root,
            },
        },
    })
}

async fn rpc(
    nc: &async_nats::Client,
    origin: &str,
    kind: &str,
    data: Value,
) -> anyhow::Result<Value> {
    let inbox = nc.new_inbox();
    let mut replies = nc.subscribe(inbox.clone()).await?;
    let request = envelope(origin, kind, data);
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    nc.publish_with_headers(
        durable_nats::stream::publish_subject(origin),
        headers,
        serde_json::to_vec(&request)?.into(),
    )
    .await?;
    nc.flush().await?;
    let message = tokio::time::timeout(Duration::from_secs(10), replies.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for {kind} reply"))?
        .ok_or_else(|| anyhow::anyhow!("{kind} reply subscription closed"))?;
    let response: Value = serde_json::from_slice(&message.payload)?;
    let status = response["head"]["status"].as_i64().unwrap_or_default();
    anyhow::ensure!(status < 400, "{kind} failed: {response}");
    Ok(response)
}

async fn publish_request(
    js: &async_nats::jetstream::Context,
    origin: &str,
    request: &Value,
) -> anyhow::Result<u64> {
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", "workflow.internal.noreply");
    let ack = js
        .publish_with_headers(
            durable_nats::stream::publish_subject(origin),
            headers,
            serde_json::to_vec(request)?.into(),
        )
        .await?
        .await?;
    Ok(ack.sequence)
}

async fn raw_state(kv: &Store, origin: &str) -> anyhow::Result<(Vec<u8>, u64)> {
    let entry = kv
        .entry(&durable_nats::store::kv_key(origin))
        .await?
        .ok_or_else(|| anyhow::anyhow!("state for {origin} is missing"))?;
    Ok((entry.value.to_vec(), entry.revision))
}

async fn wait_for_state(
    kv: &Store,
    origin: &str,
    what: &str,
    predicate: impl Fn(&Value) -> bool,
) -> anyhow::Result<Value> {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(Some(entry)) = kv.entry(&durable_nats::store::kv_key(origin)).await {
                if let Ok(value) = serde_json::from_slice::<Value>(&entry.value) {
                    if predicate(&value) {
                        return value;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for {what}"))
}

async fn wait_for_resolved(
    kv: &Store,
    origin: &str,
    ids: &[String],
    within: Duration,
) -> anyhow::Result<()> {
    tokio::time::timeout(within, async {
        loop {
            if let Ok(Some(entry)) = kv.entry(&durable_nats::store::kv_key(origin)).await {
                if let Ok(value) = serde_json::from_slice::<Value>(&entry.value) {
                    if ids.iter().all(|id| {
                        value["promises"][id]["state"]
                            .as_str()
                            .is_some_and(|state| state == "resolved")
                    }) {
                        return;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for healthy workflows"))
}

async fn wait_for_advisory(
    advisories: &mut Subscriber,
    stream_seq: Option<u64>,
) -> anyhow::Result<(u64, u64)> {
    tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(message) = advisories.next().await {
            let value: Value = serde_json::from_slice(&message.payload)?;
            let seq = value["stream_seq"].as_u64().unwrap_or_default();
            if stream_seq.is_none_or(|expected| expected == seq) {
                let deliveries = value["deliveries"].as_u64().unwrap_or_default();
                return Ok((seq, deliveries));
            }
        }
        anyhow::bail!("advisory subscription closed")
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for max-deliveries advisory"))?
}

#[derive(Debug, Clone)]
struct Execution {
    id: String,
    version: i64,
}

async fn wait_execute(
    subscription: &mut Subscriber,
    wanted_id: Option<&str>,
) -> anyhow::Result<Execution> {
    tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(message) = subscription.next().await {
            let value: Value = match serde_json::from_slice(&message.payload) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if value["kind"] != "execute" {
                continue;
            }
            let id = value["data"]["task"]["id"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if wanted_id.is_some_and(|wanted| wanted != id) {
                continue;
            }
            let version = value["data"]["task"]["version"]
                .as_i64()
                .unwrap_or_default();
            return Ok(Execution { id, version });
        }
        anyhow::bail!("worker subscription closed")
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for execute"))?
}

async fn repair_output(
    nats_url: &str,
    stream_seq: u64,
    origin: &str,
    extra: &[&str],
) -> anyhow::Result<std::process::Output> {
    let sequence = stream_seq.to_string();
    let mut args = vec![
        "repair",
        "--nats-url",
        nats_url,
        "--stream-seq",
        sequence.as_str(),
        "--origin",
        origin,
    ];
    args.extend_from_slice(extra);
    Ok(Command::new(BINARY).args(args).output().await?)
}

async fn inspect_run(nats_url: &str, origin: &str, id: &str) -> anyhow::Result<Value> {
    let output = Command::new(BINARY)
        .args([
            "promises",
            "inspect",
            id,
            "--nats-url",
            nats_url,
            "--origin",
            origin,
            "--json",
        ])
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "inspect failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn stream_last_sequence(js: &async_nats::jetstream::Context) -> anyhow::Result<u64> {
    let mut stream = js.get_stream(durable_nats::stream::STREAM_NAME).await?;
    Ok(stream.info().await?.state.last_sequence)
}

async fn stream_request(
    js: &async_nats::jetstream::Context,
    sequence: u64,
) -> anyhow::Result<(String, Value)> {
    let response: Value = js
        .request(
            format!("STREAM.MSG.GET.{}", durable_nats::stream::STREAM_NAME),
            &json!({"seq": sequence}),
        )
        .await?;
    anyhow::ensure!(response.get("error").is_none(), "stream lookup: {response}");
    let message = &response["message"];
    let subject = message["subject"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("stream message omitted subject"))?
        .to_owned();
    let encoded = message["data"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("stream message omitted data"))?;
    let payload = STANDARD.decode(encoded)?;
    Ok((subject, serde_json::from_slice(&payload)?))
}

async fn wait_for_task_timeout(
    js: &async_nats::jetstream::Context,
    from_sequence: u64,
    task_id: &str,
    timeout_at: i64,
) -> anyhow::Result<u64> {
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut next = from_sequence;
        loop {
            let last = stream_last_sequence(js).await?;
            for sequence in next..=last {
                if let Ok((subject, payload)) = stream_request(js, sequence).await {
                    if subject.starts_with("workflow.requests.")
                        && payload["kind"] == "task.timeout"
                        && payload["data"]["id"].as_str() == Some(task_id)
                        && payload["data"]["timeoutAt"].as_i64() == Some(timeout_at)
                    {
                        return Ok(sequence);
                    }
                }
            }
            next = last.saturating_add(1);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for retained task timeout"))?
}

struct WorkerHandle {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    observed: Arc<Mutex<Vec<String>>>,
    side_effects: Arc<AtomicUsize>,
}

impl WorkerHandle {
    async fn shutdown(self) {
        let _ = self.stop.send(false);
        let _ = tokio::time::timeout(Duration::from_secs(3), self.task).await;
    }
}

fn spawn_worker(nc: &async_nats::Client, origin: &str, functions: &[&str]) -> WorkerHandle {
    let (stop, mut stop_rx) = watch::channel(true);
    let registered = Arc::new(Mutex::new(
        functions
            .iter()
            .map(|function| (*function).to_owned())
            .collect::<HashSet<_>>(),
    ));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let side_effects = Arc::new(AtomicUsize::new(0));
    let worker_registered = Arc::clone(&registered);
    let worker_observed = Arc::clone(&observed);
    let worker_effects = Arc::clone(&side_effects);
    let nc = nc.clone();
    let origin = origin.to_owned();
    let task = tokio::spawn(async move {
        let mut subscription = match nc.subscribe(WORKER_SUBJECT).await {
            Ok(subscription) => subscription,
            Err(error) => {
                eprintln!("worker subscribe failed: {error}");
                return;
            }
        };
        loop {
            tokio::select! {
                changed = stop_rx.changed() => {
                    if changed.is_err() || !*stop_rx.borrow() {
                        break;
                    }
                }
                message = subscription.next() => {
                    let Some(message) = message else { break };
                    let Ok(execute) = serde_json::from_slice::<Value>(&message.payload) else {
                        continue;
                    };
                    if execute["kind"] != "execute" {
                        continue;
                    }
                    let Some(id) = execute["data"]["task"]["id"].as_str() else {
                        continue;
                    };
                    let id = id.to_owned();
                    let version = execute["data"]["task"]["version"].as_i64().unwrap_or_default();
                    worker_observed.lock().expect("observed lock").push(id.clone());
                    let Ok(promise) = rpc(&nc, &origin, "promise.get", json!({"id": id})).await else {
                        continue;
                    };
                    let function = promise["data"]["promise"]["tags"]["workflow:fn"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    if !worker_registered.lock().expect("registry lock").contains(&function) {
                        continue;
                    }
                    let Ok(acquired) = rpc(
                        &nc,
                        &origin,
                        "task.acquire",
                        json!({
                            "id": id,
                            "version": version,
                            "pid": "parked-test-worker",
                            "ttl": 60_000,
                        }),
                    )
                    .await
                    else {
                        continue;
                    };
                    let acquired_version = acquired["data"]["task"]["version"]
                        .as_i64()
                        .unwrap_or_default();
                    worker_effects.fetch_add(1, Ordering::SeqCst);
                    let action = json!({
                        "kind": "promise.settle",
                        "data": {
                            "id": id,
                            "state": "resolved",
                            "value": {"data": encoded(&json!({"ok": true}))},
                        },
                    });
                    let _ = rpc(
                        &nc,
                        &origin,
                        "task.fulfill",
                        json!({
                            "id": id,
                            "version": acquired_version,
                            "action": action,
                        }),
                    )
                    .await;
                }
            }
        }
    });
    WorkerHandle {
        stop,
        task,
        observed,
        side_effects,
    }
}

async fn wait_until(mut predicate: impl FnMut() -> bool, what: &str) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if predicate() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for {what}"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn engine_unreadable_input_cap_repair_preserves_identity_and_journal() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let mut broker = broker(Some(2), 500).await?;
    let origin = "parked-engine-input";
    let root = "order-1";
    let child = "order-1/0";
    let timeout_at = chrono::Utc::now().timestamp_millis() + 600_000;
    let child_side_effects = Arc::new(AtomicUsize::new(0));

    let mut worker = broker.nc.subscribe(WORKER_SUBJECT).await?;
    let root_request = promise_create(origin, root, "root-fn", json!({}), timeout_at);
    publish_request(&broker.js, origin, &root_request).await?;

    let root_execute = wait_execute(&mut worker, Some(root)).await?;
    assert_eq!(root_execute.id, root);
    assert_eq!(root_execute.version, 0);
    let acquired = rpc(
        &broker.nc,
        origin,
        "task.acquire",
        json!({
            "id": root,
            "version": root_execute.version,
            "pid": "parked-test-root",
            "ttl": 60_000,
        }),
    )
    .await?;
    let root_version = acquired["data"]["task"]["version"].as_i64().unwrap();
    assert_eq!(root_version, 1);

    let child_action = child_create(root, child, timeout_at);
    let fenced = rpc(
        &broker.nc,
        origin,
        "task.fence",
        json!({
            "id": root,
            "version": root_version,
            "action": child_action,
        }),
    )
    .await?;
    assert_eq!(fenced["data"]["action"]["data"]["promise"]["id"], child);

    let suspend_action = json!({
        "kind": "promise.register_callback",
        "data": {"awaiter": root, "awaited": child},
    });
    rpc(
        &broker.nc,
        origin,
        "task.suspend",
        json!({
            "id": root,
            "version": root_version,
            "actions": [suspend_action],
        }),
    )
    .await?;

    let child_execute = wait_execute(&mut worker, Some(child)).await?;
    let child_acquired = rpc(
        &broker.nc,
        origin,
        "task.acquire",
        json!({
            "id": child,
            "version": child_execute.version,
            "pid": "parked-test-child",
            "ttl": 60_000,
        }),
    )
    .await?;
    let child_version = child_acquired["data"]["task"]["version"].as_i64().unwrap();
    child_side_effects.fetch_add(1, Ordering::SeqCst);
    let settle_child = json!({
        "kind": "promise.settle",
        "data": {
            "id": child,
            "state": "resolved",
            "value": {"data": encoded(&json!({"charged": true}))},
        },
    });
    rpc(
        &broker.nc,
        origin,
        "task.fulfill",
        json!({
            "id": child,
            "version": child_version,
            "action": settle_child,
        }),
    )
    .await?;

    wait_for_state(&broker.kv, origin, "root resume", |state| {
        state["tasks"][root]["state"] == "pending"
            && state["promises"][child]["state"] == "resolved"
    })
    .await?;

    broker.stop().await?;
    let (valid_state, _) = raw_state(&broker.kv, origin).await?;
    let task_timeout_at = serde_json::from_slice::<Value>(&valid_state).unwrap()["tasks"][root]
        ["timeoutAt"]
        .as_i64()
        .expect("root retry deadline");
    let from_sequence = 1;

    broker
        .kv
        .put(
            &durable_nats::store::kv_key(origin),
            b"not-json".to_vec().into(),
        )
        .await?;
    let timeout_sequence =
        wait_for_task_timeout(&broker.js, from_sequence, root, task_timeout_at).await?;

    let mut advisories = broker.nc.subscribe(ADVISORIES).await?;
    broker.start(Some(2), 500).await;
    let (advisory_sequence, deliveries) =
        wait_for_advisory(&mut advisories, Some(timeout_sequence)).await?;
    assert_eq!(advisory_sequence, timeout_sequence);
    assert!(deliveries >= 2);

    let corrupt_before_dry_run = raw_state(&broker.kv, origin).await?;
    let messages_before_dry_run = stream_last_sequence(&broker.js).await?;
    let dry_run = repair_output(
        &broker.nats_url,
        timeout_sequence,
        origin,
        &["--dry-run", "--task-id", root, "--promise-id", root],
    )
    .await?;
    assert!(
        dry_run.status.success(),
        "dry run failed: {}",
        String::from_utf8_lossy(&dry_run.stderr)
    );
    let receipt: Value = serde_json::from_slice(&dry_run.stdout)?;
    assert_eq!(receipt["reason"], "max-deliveries");
    assert_eq!(receipt["promise_id"], root);
    assert_eq!(receipt["task_id"], root);
    assert_eq!(receipt["published"], false);
    assert_eq!(raw_state(&broker.kv, origin).await?, corrupt_before_dry_run);
    assert_eq!(
        stream_last_sequence(&broker.js).await?,
        messages_before_dry_run
    );

    let wrong_identity = repair_output(
        &broker.nats_url,
        timeout_sequence,
        origin,
        &["--dry-run", "--task-id", "a-different-task"],
    )
    .await?;
    assert!(!wrong_identity.status.success());
    assert_eq!(raw_state(&broker.kv, origin).await?, corrupt_before_dry_run);

    broker
        .kv
        .put(&durable_nats::store::kv_key(origin), valid_state.into())
        .await?;
    let restored = raw_state(&broker.kv, origin).await?;

    let mut replay_worker = broker.nc.subscribe(WORKER_SUBJECT).await?;
    let repair = repair_output(
        &broker.nats_url,
        timeout_sequence,
        origin,
        &["--task-id", root, "--promise-id", root],
    )
    .await?;
    assert!(
        repair.status.success(),
        "repair failed: {}",
        String::from_utf8_lossy(&repair.stderr)
    );
    let repair_receipt: Value = serde_json::from_slice(&repair.stdout)?;
    assert_eq!(repair_receipt["published"], true);
    assert_eq!(repair_receipt["promise_id"], root);
    assert_eq!(repair_receipt["task_id"], root);

    let replay_execute = wait_execute(&mut replay_worker, None).await?;
    assert_eq!(replay_execute.id, root);
    assert_eq!(
        replay_execute.version, 1,
        "repair must reuse the task version"
    );
    let replay_acquired = rpc(
        &broker.nc,
        origin,
        "task.acquire",
        json!({
            "id": root,
            "version": replay_execute.version,
            "pid": "parked-test-replay",
            "ttl": 60_000,
        }),
    )
    .await?;
    let replay_version = replay_acquired["data"]["task"]["version"].as_i64().unwrap();
    let child_state = rpc(&broker.nc, origin, "promise.get", json!({"id": child})).await?;
    assert_eq!(child_state["data"]["promise"]["state"], "resolved");
    // Replay reads the resolved journal child instead of executing its effect.
    if child_state["data"]["promise"]["state"] != "resolved" {
        child_side_effects.fetch_add(1, Ordering::SeqCst);
    }
    let settle_root = json!({
        "kind": "promise.settle",
        "data": {
            "id": root,
            "state": "resolved",
            "value": {"data": encoded(&json!({"replayed": true}))},
        },
    });
    rpc(
        &broker.nc,
        origin,
        "task.fulfill",
        json!({
            "id": root,
            "version": replay_version,
            "action": settle_root,
        }),
    )
    .await?;

    let final_state = wait_for_state(&broker.kv, origin, "replayed root", |state| {
        state["promises"][root]["state"] == "resolved"
            && state["tasks"][root]["state"] == "fulfilled"
    })
    .await?;
    assert_eq!(final_state["promises"][root]["id"], root);
    assert_eq!(final_state["tasks"][root]["id"], root);
    assert_eq!(final_state["promises"][child]["id"], child);
    assert_eq!(final_state["tasks"][child]["id"], child);
    assert_eq!(
        child_side_effects.load(Ordering::SeqCst),
        1,
        "journaled child must not re-execute"
    );

    let before_second_repair = raw_state(&broker.kv, origin).await?;
    let messages_before_second_repair = stream_last_sequence(&broker.js).await?;
    let second = repair_output(
        &broker.nats_url,
        timeout_sequence,
        origin,
        &["--task-id", root, "--promise-id", root],
    )
    .await?;
    assert!(second.status.success());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        stream_last_sequence(&broker.js).await?,
        messages_before_second_repair,
        "the same repair message id must be deduplicated"
    );
    assert_eq!(raw_state(&broker.kv, origin).await?, before_second_repair);

    assert!(restored.1 > 0);
    broker.stop().await?;
    Ok(())
}

// The engine stores task input opaquely. This protocol-level worker follows
// the worker contract: acquire, fail to decode the param, and settle rejected.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn worker_unreadable_input_is_terminal_and_replay_cannot_requeue_it() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let mut broker = broker(Some(2), 60_000).await?;
    let origin = "parked-worker-input";
    let task_id = "decode-task";
    let timeout_at = chrono::Utc::now().timestamp_millis() + 600_000;
    let mut advisories = broker.nc.subscribe(ADVISORIES).await?;
    let mut worker = broker.nc.subscribe(WORKER_SUBJECT).await?;

    let request = envelope(
        origin,
        "promise.create",
        json!({
            "id": task_id,
            "timeoutAt": timeout_at,
            "param": {"data": "***not-base64***"},
            "tags": {
                "workflow:fn": "decode-fn",
                "workflow:target": WORKER_TARGET,
            },
        }),
    );
    let sequence = publish_request(&broker.js, origin, &request).await?;
    let execute = wait_execute(&mut worker, Some(task_id)).await?;
    let acquired = rpc(
        &broker.nc,
        origin,
        "task.acquire",
        json!({
            "id": task_id,
            "version": execute.version,
            "pid": "parked-test-decoder",
            "ttl": 60_000,
        }),
    )
    .await?;
    let acquired_version = acquired["data"]["task"]["version"].as_i64().unwrap();
    let param = acquired["data"]["promise"]["param"]["data"]
        .as_str()
        .unwrap_or_default();
    assert!(
        STANDARD.decode(param).is_err(),
        "fixture must be undecodable"
    );

    let settle = json!({
        "kind": "promise.settle",
        "data": {
            "id": task_id,
            "state": "rejected",
            "value": {
                "headers": {"workflow:error": "decode_error"},
                "data": encoded(&json!("task input could not be decoded")),
            },
        },
    });
    rpc(
        &broker.nc,
        origin,
        "task.fulfill",
        json!({
            "id": task_id,
            "version": acquired_version,
            "action": settle,
        }),
    )
    .await?;

    let terminal = wait_for_state(&broker.kv, origin, "decode rejection", |state| {
        state["promises"][task_id]["state"] == "rejected"
            && state["tasks"][task_id]["state"] == "fulfilled"
    })
    .await?;
    assert_eq!(terminal["promises"][task_id]["id"], task_id);
    assert_eq!(terminal["tasks"][task_id]["id"], task_id);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), advisories.next())
            .await
            .is_err(),
        "a successful decode-rejection request must not hit the delivery cap"
    );

    let inspection = inspect_run(&broker.nats_url, origin, task_id).await?;
    assert_eq!(inspection["root"]["id"], task_id);
    assert_eq!(inspection["root"]["state"], "rejected");
    assert_eq!(inspection["observations"]["taskState"], "fulfilled");
    assert_eq!(inspection["reason"]["kind"], "terminal");
    assert!(
        inspection["root"]["value"]
            .as_str()
            .unwrap_or_default()
            .contains("decode_error"),
        "inspection must expose the worker's decode failure"
    );

    let before_dry_run = raw_state(&broker.kv, origin).await?;
    let dry_run = repair_output(
        &broker.nats_url,
        sequence,
        origin,
        &["--dry-run", "--task-id", task_id, "--promise-id", task_id],
    )
    .await?;
    assert!(dry_run.status.success());
    let dry_receipt: Value = serde_json::from_slice(&dry_run.stdout)?;
    assert_eq!(dry_receipt["promise_id"], task_id);
    assert_eq!(dry_receipt["task_id"], task_id);
    assert_eq!(dry_receipt["published"], false);
    assert_eq!(raw_state(&broker.kv, origin).await?, before_dry_run);

    let replay = repair_output(
        &broker.nats_url,
        sequence,
        origin,
        &["--task-id", task_id, "--promise-id", task_id],
    )
    .await?;
    assert!(replay.status.success());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        raw_state(&broker.kv, origin).await?,
        before_dry_run,
        "replaying a settled create must not create a new promise or task"
    );
    let after = raw_state(&broker.kv, origin).await?;
    let after_state: Value = serde_json::from_slice(&after.0)?;
    assert_eq!(after_state["promises"][task_id]["state"], "rejected");
    assert_eq!(after_state["tasks"][task_id]["state"], "fulfilled");
    assert!(after_state["promises"]
        .get(format!("{task_id}/0"))
        .is_none());

    broker.stop().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn unregistered_function_resumes_when_a_worker_registers() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let mut broker = broker(Some(2), 500).await?;
    let origin = "parked-no-worker";
    let task_id = "needs-worker";
    let timeout_at = chrono::Utc::now().timestamp_millis() + 600_000;

    let unregistered = spawn_worker(&broker.nc, origin, &[]);
    let request = promise_create(
        origin,
        task_id,
        "not-registered",
        json!({"args": []}),
        timeout_at,
    );
    let sequence = publish_request(&broker.js, origin, &request).await?;
    wait_until(
        || {
            unregistered
                .observed
                .lock()
                .expect("observed lock")
                .iter()
                .any(|id| id == task_id)
        },
        "unregistered worker observation",
    )
    .await?;

    let inspection = inspect_run(&broker.nats_url, origin, task_id).await?;
    assert_eq!(inspection["root"]["id"], task_id);
    assert_eq!(inspection["reason"]["kind"], "unknown");
    assert_eq!(inspection["reason"]["action"], "check_workers");
    assert_eq!(inspection["observations"]["taskState"], "pending");
    assert!(
        inspection["missingEvidence"]
            .as_array()
            .is_some_and(|items| items
                .iter()
                .any(|item| item == "worker registration and capacity")),
        "inspection must state the missing worker evidence"
    );

    unregistered.shutdown().await;
    broker.stop().await?;
    let before_dry_run = raw_state(&broker.kv, origin).await?;
    let dry_run = repair_output(
        &broker.nats_url,
        sequence,
        origin,
        &["--dry-run", "--task-id", task_id, "--promise-id", task_id],
    )
    .await?;
    assert!(dry_run.status.success());
    let receipt: Value = serde_json::from_slice(&dry_run.stdout)?;
    assert_eq!(receipt["promise_id"], task_id);
    assert_eq!(receipt["task_id"], task_id);
    assert_eq!(receipt["published"], false);
    assert_eq!(raw_state(&broker.kv, origin).await?, before_dry_run);

    let replay = repair_output(
        &broker.nats_url,
        sequence,
        origin,
        &["--task-id", task_id, "--promise-id", task_id],
    )
    .await?;
    assert!(replay.status.success());
    assert_eq!(
        raw_state(&broker.kv, origin).await?,
        before_dry_run,
        "repair replay must not create fresh intent while the engine is stopped"
    );

    broker.start(Some(2), 500).await;
    let registered = spawn_worker(&broker.nc, origin, &["not-registered"]);
    wait_until(
        || registered.side_effects.load(Ordering::SeqCst) == 1,
        "registered worker completion",
    )
    .await?;
    let completed = wait_for_state(&broker.kv, origin, "worker completion", |state| {
        state["promises"][task_id]["state"] == "resolved"
            && state["tasks"][task_id]["state"] == "fulfilled"
    })
    .await?;
    assert_eq!(completed["promises"][task_id]["id"], task_id);
    assert_eq!(completed["tasks"][task_id]["id"], task_id);
    assert_eq!(completed["promises"].as_object().unwrap().len(), 1);
    assert_eq!(completed["tasks"].as_object().unwrap().len(), 1);
    assert_eq!(registered.side_effects.load(Ordering::SeqCst), 1);

    registered.shutdown().await;
    broker.stop().await?;
    Ok(())
}

async fn healthy_batch(
    broker: &TestBroker,
    worker: &WorkerHandle,
    origin: &str,
    batch: &str,
    count: usize,
) -> anyhow::Result<Duration> {
    let timeout_at = chrono::Utc::now().timestamp_millis() + 600_000;
    let ids: Vec<String> = (0..count)
        .map(|index| format!("healthy-{batch}-{index}"))
        .collect();
    let effects_before = worker.side_effects.load(Ordering::SeqCst);
    let started = Instant::now();
    for id in &ids {
        let request = promise_create(origin, id, "healthy-fn", json!({"ok": true}), timeout_at);
        publish_request(&broker.js, origin, &request).await?;
    }
    wait_for_resolved(&broker.kv, origin, &ids, Duration::from_secs(15)).await?;
    let elapsed = started.elapsed();
    assert_eq!(
        worker.side_effects.load(Ordering::SeqCst) - effects_before,
        count,
        "each healthy workflow should execute once"
    );
    Ok(elapsed)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn healthy_origins_progress_while_an_item_is_parked_and_repaired() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let mut broker = broker(Some(2), 60_000).await?;
    let healthy_origin = "parked-healthy-origin";
    let worker = spawn_worker(&broker.nc, healthy_origin, &["healthy-fn"]);
    let count = 20usize;
    let bound = Duration::from_secs(15);

    let baseline = healthy_batch(&broker, &worker, healthy_origin, "baseline", count).await?;
    assert!(baseline < bound, "baseline healthy batch exceeded bound");

    let parked_origin = "parked-measurement-origin";
    let parked_id = "parked-measurement-request";
    let timeout_at = chrono::Utc::now().timestamp_millis() + 600_000;
    broker
        .kv
        .put(
            &durable_nats::store::kv_key(parked_origin),
            b"not-json".to_vec().into(),
        )
        .await?;
    let mut advisories = broker.nc.subscribe(ADVISORIES).await?;
    let parked_request =
        promise_create(parked_origin, parked_id, "parked-fn", json!({}), timeout_at);
    let parked_sequence = publish_request(&broker.js, parked_origin, &parked_request).await?;
    wait_for_advisory(&mut advisories, Some(parked_sequence)).await?;

    let with_parked = healthy_batch(&broker, &worker, healthy_origin, "with-parked", count).await?;
    assert!(
        with_parked < bound,
        "healthy batch with a parked item exceeded bound"
    );

    broker
        .kv
        .put(
            &durable_nats::store::kv_key(parked_origin),
            serde_json::to_vec(&durable_nats::store::OriginState::new(parked_origin))?.into(),
        )
        .await?;

    let repair_nats_url = broker.nats_url.clone();
    let repair_origin = parked_origin.to_owned();
    let repair_task = tokio::spawn(async move {
        repair_output(&repair_nats_url, parked_sequence, &repair_origin, &[]).await
    });
    let during_repair =
        healthy_batch(&broker, &worker, healthy_origin, "during-repair", count).await?;
    let repair_output = repair_task.await??;
    assert!(
        repair_output.status.success(),
        "repair failed: {}",
        String::from_utf8_lossy(&repair_output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&repair_output.stdout)?;
    assert_eq!(receipt["published"], true);
    assert!(
        during_repair < bound,
        "healthy batch during repair exceeded bound"
    );

    eprintln!(
        "MEASURED healthy_batch count={count} baseline_ms={} with_parked_ms={} during_repair_ms={} bound_ms={}",
        baseline.as_millis(),
        with_parked.as_millis(),
        during_repair.as_millis(),
        bound.as_millis()
    );

    worker.shutdown().await;
    broker.stop().await?;
    Ok(())
}
