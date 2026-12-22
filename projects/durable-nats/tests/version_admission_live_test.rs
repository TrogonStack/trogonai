//! Live acceptance for function-version admission and routing.
//!
//! Run with Docker and an explicit opt-in:
//!
//!   DURABLE_NATS_LIVE_REQUIRED=1 cargo test --test version_admission_live_test \
//!     -- --ignored --test-threads=1

use std::time::Duration;

use async_nats::HeaderMap;
use durable_nats::protocol::VERSION;
use futures::StreamExt;
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::{oneshot, watch};
use tokio::time::{sleep, Instant};
use trogon_nats::test_support::{published_port, start_tied};

fn live_required() -> bool {
    std::env::var("DURABLE_NATS_LIVE_REQUIRED").is_ok()
}

fn corr() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn nats_request(
    nc: &async_nats::Client,
    origin: &str,
    kind: &str,
    data: Value,
) -> anyhow::Result<Value> {
    let inbox = nc.new_inbox();
    let mut sub = nc.subscribe(inbox.clone()).await?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    let envelope = json!({
        "kind": kind,
        "head": {
            "corrId": format!("version-live-{}", corr()),
            "version": VERSION,
            "workflow:origin": origin,
        },
        "data": data,
    });
    nc.publish_with_headers(
        durable_nats::stream::publish_subject(origin),
        headers,
        serde_json::to_vec(&envelope)?.into(),
    )
    .await?;
    let message = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("NATS reply subscription closed"))?;
    Ok(serde_json::from_slice(&message.payload)?)
}

async fn subscribe(
    nc: &async_nats::Client,
    subject: &str,
) -> anyhow::Result<async_nats::Subscriber> {
    let sub = nc.subscribe(subject.to_owned()).await?;
    nc.flush().await?;
    Ok(sub)
}

async fn next_execute(
    sub: &mut async_nats::Subscriber,
    subject: &str,
) -> anyhow::Result<(String, Value)> {
    let message = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("execute subscription closed"))?;
    assert_eq!(message.subject.to_string(), subject);
    let value: Value = serde_json::from_slice(&message.payload)?;
    assert_eq!(value["kind"], "execute", "{value}");
    Ok((message.subject.to_string(), value))
}

fn create_data(id: &str, function: &str, version: Option<&str>) -> Value {
    let mut tags = json!({
        "workflow:target": "nats://workers.main",
        "workflow:fn": function,
    });
    if let Some(version) = version {
        tags["workflow:fn-version"] = json!(version);
    }
    json!({
        "id": id,
        "timeoutAt": chrono::Utc::now().timestamp_millis() + 120_000,
        "param": {},
        "tags": tags,
    })
}

async fn create_promise(
    nc: &async_nats::Client,
    origin: &str,
    id: &str,
    function: &str,
    version: Option<&str>,
) -> Value {
    let response = nats_request(
        nc,
        origin,
        "promise.create",
        create_data(id, function, version),
    )
    .await
    .unwrap();
    assert_eq!(response["head"]["status"], 200, "{response}");
    response
}

async fn acquire(
    nc: &async_nats::Client,
    origin: &str,
    id: &str,
    version: i64,
    declaration: Value,
) -> Value {
    nats_request(
        nc,
        origin,
        "task.acquire",
        json!({
            "id": id,
            "version": version,
            "pid": "version-live-worker",
            "ttl": 30_000,
            "declaration": declaration,
        }),
    )
    .await
    .unwrap()
}

async fn fulfill(nc: &async_nats::Client, origin: &str, id: &str, version: i64) -> Value {
    nats_request(
        nc,
        origin,
        "task.fulfill",
        json!({
            "id": id,
            "version": version,
            "action": {
                "kind": "promise.settle",
                "head": {"corrId": "settle", "version": VERSION},
                "data": {"id": id, "state": "resolved", "value": {}}
            }
        }),
    )
    .await
    .unwrap()
}

async fn task_get(nc: &async_nats::Client, origin: &str, id: &str) -> Value {
    let response = nats_request(nc, origin, "task.get", json!({"id": id}))
        .await
        .unwrap();
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"]["task"].clone()
}

async fn inspect(nc: &async_nats::Client, origin: &str, id: &str) -> Value {
    let response = nats_request(nc, origin, "run.inspect", json!({"id": id}))
        .await
        .unwrap();
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"].clone()
}

struct Harness {
    _container: testcontainers::ContainerAsync<GenericImage>,
    nc: async_nats::Client,
    http_addr: std::net::SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    nats_server: tokio::task::JoinHandle<anyhow::Result<()>>,
    http_server: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Harness {
    async fn start() -> anyhow::Result<Self> {
        let container = start_tied(|| {
            GenericImage::new("nats", "2.14.6")
                .with_exposed_port(4222.tcp())
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_cmd(["-js"])
        })
        .await?;
        let port = published_port(&container, 4222).await;
        let nats_url = format!("nats://127.0.0.1:{port}");
        let nc = {
            let __nats_address = &nats_url;
            trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
            async_nats::connect(__nats_address).await
        }?;
        let js = async_nats::jetstream::new(nc.clone());
        durable_nats::stream::ensure_stream(&js, 1).await?;
        let kv = durable_nats::stream::ensure_kv(&js).await?;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let http_addr = listener.local_addr()?;
        drop(listener);

        let (shutdown_tx, shutdown_rx) = watch::channel(true);
        let (nats_ready_tx, nats_ready_rx) = oneshot::channel();
        let (http_ready_tx, http_ready_rx) = oneshot::channel();
        let nats_server = tokio::spawn(durable_nats::server::serve_with_debug_flag(
            shutdown_rx.clone(),
            nc.clone(),
            js.clone(),
            nats_url,
            durable_nats::protocol::TASK_RETRY_TTL,
            1,
            vec![],
            false,
            durable_nats::debug::DebugMode::default(),
            Some(nats_ready_tx),
        ));
        let http_server = tokio::spawn(durable_nats::connectrpc::serve_connectrpc_with_debug_flag(
            http_addr,
            nc.clone(),
            js,
            kv,
            shutdown_rx,
            durable_nats::debug::DebugMode::default(),
            durable_nats::protocol::TASK_RETRY_TTL,
            Some(http_ready_tx),
        ));
        tokio::time::timeout(Duration::from_secs(10), nats_ready_rx).await??;
        tokio::time::timeout(Duration::from_secs(10), http_ready_rx).await??;
        Ok(Self {
            _container: container,
            nc,
            http_addr,
            shutdown_tx,
            nats_server,
            http_server,
        })
    }

    async fn shutdown(self) {
        let _ = self.shutdown_tx.send(false);
        let _ = tokio::time::timeout(Duration::from_secs(5), self.nats_server).await;
        let _ = tokio::time::timeout(Duration::from_secs(5), self.http_server).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and DURABLE_NATS_LIVE_REQUIRED=1"]
async fn untagged_run_completes_exactly_as_before() -> anyhow::Result<()> {
    if !live_required() {
        eprintln!("skipping; set DURABLE_NATS_LIVE_REQUIRED=1");
        return Ok(());
    }
    let harness = Harness::start().await?;
    let origin = "version-live-legacy";
    let mut worker = subscribe(&harness.nc, "workers.main").await?;
    create_promise(&harness.nc, origin, "run", "work", None).await;
    let (subject, execute) = next_execute(&mut worker, "workers.main").await?;
    assert_eq!(subject, "workers.main");
    assert_eq!(execute["data"]["task"]["id"], "run");
    let version = execute["data"]["task"]["version"].as_i64().unwrap();

    let acquired = acquire(&harness.nc, origin, "run", version, json!([])).await;
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let acquired_version = acquired["data"]["task"]["version"].as_i64().unwrap();
    let fulfilled = fulfill(&harness.nc, origin, "run", acquired_version).await;
    assert_eq!(fulfilled["head"]["status"], 200, "{fulfilled}");
    assert_eq!(
        task_get(&harness.nc, origin, "run").await["state"],
        "fulfilled"
    );
    harness.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and DURABLE_NATS_LIVE_REQUIRED=1"]
async fn version_mismatch_refuses_before_a_v2_worker_can_acquire() -> anyhow::Result<()> {
    if !live_required() {
        eprintln!("skipping; set DURABLE_NATS_LIVE_REQUIRED=1");
        return Ok(());
    }
    let harness = Harness::start().await?;
    let origin = "version-live-refusal";
    let mut worker = subscribe(&harness.nc, "workers.main.v2").await?;
    create_promise(&harness.nc, origin, "run", "work", Some("v2")).await;
    let (_, execute) = next_execute(&mut worker, "workers.main.v2").await?;
    let offered_version = execute["data"]["task"]["version"].as_i64().unwrap();

    let refused = acquire(
        &harness.nc,
        origin,
        "run",
        offered_version,
        json!([{"function": "work", "version": "v1"}]),
    )
    .await;
    assert_eq!(refused["head"]["status"], 409, "{refused}");
    assert_eq!(refused["data"]["reason"], "version_mismatch", "{refused}");

    let parked = task_get(&harness.nc, origin, "run").await;
    assert_eq!(parked["state"], "pending");
    assert_eq!(parked["version"].as_i64().unwrap(), offered_version);
    for field in ["attempt", "attemptCount", "policyId", "failureClass"] {
        assert!(parked.get(field).is_none(), "{field}: {parked}");
    }

    let acquired = acquire(
        &harness.nc,
        origin,
        "run",
        offered_version,
        json!([{"function": "work", "version": "v2"}]),
    )
    .await;
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let acquired_version = acquired["data"]["task"]["version"].as_i64().unwrap();
    let fulfilled = fulfill(&harness.nc, origin, "run", acquired_version).await;
    assert_eq!(fulfilled["head"]["status"], 200, "{fulfilled}");
    harness.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and DURABLE_NATS_LIVE_REQUIRED=1"]
async fn parked_task_reports_version_unavailable_and_announce_wakes_it() -> anyhow::Result<()> {
    if !live_required() {
        eprintln!("skipping; set DURABLE_NATS_LIVE_REQUIRED=1");
        return Ok(());
    }
    let harness = Harness::start().await?;
    let origin = "version-live-parked";
    let mut worker = subscribe(&harness.nc, "workers.main.v2").await?;
    create_promise(&harness.nc, origin, "run", "work", Some("v2")).await;
    let (_, execute) = next_execute(&mut worker, "workers.main.v2").await?;
    let offered_version = execute["data"]["task"]["version"].as_i64().unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let inspection = loop {
        let inspection = inspect(&harness.nc, origin, "run").await;
        if inspection["reason"]["kind"] == "version_unavailable" {
            break inspection;
        }
        if Instant::now() >= deadline {
            panic!("run did not report version_unavailable: {inspection}");
        }
        sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(inspection["reason"]["function"], "work");
    assert_eq!(inspection["reason"]["version"], "v2");
    assert_eq!(inspection["reason"]["subject"], "nats://workers.main.v2");
    assert_eq!(inspection["reason"]["dispatchCount"], 1);
    assert!(inspection["reason"]["lastDispatchAt"].as_i64().unwrap() > 0);

    let started = Instant::now();
    let announced = nats_request(
        &harness.nc,
        origin,
        "worker.announce",
        json!({"group": "main", "declaration": [{"function": "work", "version": "v2"}]}),
    )
    .await?;
    assert_eq!(announced["head"]["status"], 200, "{announced}");
    assert_eq!(announced["data"]["reoffered"], 1, "{announced}");
    let (_, execute) = next_execute(&mut worker, "workers.main.v2").await?;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "announce did not wake the parked task before the 30 second backstop"
    );
    assert_eq!(
        execute["data"]["task"]["version"].as_i64().unwrap(),
        offered_version
    );

    let parked = task_get(&harness.nc, origin, "run").await;
    assert_eq!(parked["parked"]["reason"], "version_unavailable");
    assert_eq!(parked["parked"]["dispatchCount"], 2);

    let acquired = acquire(
        &harness.nc,
        origin,
        "run",
        offered_version,
        json!([{"function": "work", "version": "v2"}]),
    )
    .await;
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let acquired_version = acquired["data"]["task"]["version"].as_i64().unwrap();
    let fulfilled = fulfill(&harness.nc, origin, "run", acquired_version).await;
    assert_eq!(fulfilled["head"]["status"], 200, "{fulfilled}");
    harness.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and DURABLE_NATS_LIVE_REQUIRED=1"]
async fn suspended_v1_run_resumes_on_the_v1_subject() -> anyhow::Result<()> {
    if !live_required() {
        eprintln!("skipping; set DURABLE_NATS_LIVE_REQUIRED=1");
        return Ok(());
    }
    let harness = Harness::start().await?;
    let origin = "version-live-resume";
    let mut worker = subscribe(&harness.nc, "workers.main.v1").await?;
    create_promise(&harness.nc, origin, "run", "work", Some("v1")).await;
    let (_, execute) = next_execute(&mut worker, "workers.main.v1").await?;
    let offered_version = execute["data"]["task"]["version"].as_i64().unwrap();
    let acquired = acquire(
        &harness.nc,
        origin,
        "run",
        offered_version,
        json!([{"function": "work", "version": "v1"}]),
    )
    .await;
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let acquired_version = acquired["data"]["task"]["version"].as_i64().unwrap();

    let approval = nats_request(
        &harness.nc,
        origin,
        "promise.create",
        json!({
            "id": "approval",
            "timeoutAt": chrono::Utc::now().timestamp_millis() + 120_000,
            "tags": {"workflow:external": "true"}
        }),
    )
    .await?;
    assert_eq!(approval["head"]["status"], 200, "{approval}");
    let suspended = nats_request(
        &harness.nc,
        origin,
        "task.suspend",
        json!({
            "id": "run",
            "version": acquired_version,
            "actions": [{
                "kind": "promise.register_callback",
                "head": {"corrId": "suspend", "version": VERSION},
                "data": {"awaiter": "run", "awaited": "approval"}
            }]
        }),
    )
    .await?;
    assert_eq!(suspended["head"]["status"], 200, "{suspended}");
    let settled = nats_request(
        &harness.nc,
        origin,
        "promise.settle",
        json!({"id": "approval", "state": "resolved", "value": {}}),
    )
    .await?;
    assert_eq!(settled["head"]["status"], 200, "{settled}");

    let (subject, execute) = next_execute(&mut worker, "workers.main.v1").await?;
    assert_eq!(subject, "workers.main.v1");
    let resumed_version = execute["data"]["task"]["version"].as_i64().unwrap();
    let acquired = acquire(
        &harness.nc,
        origin,
        "run",
        resumed_version,
        json!([{"function": "work", "version": "v1"}]),
    )
    .await;
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let acquired_version = acquired["data"]["task"]["version"].as_i64().unwrap();
    let fulfilled = fulfill(&harness.nc, origin, "run", acquired_version).await;
    assert_eq!(fulfilled["head"]["status"], 200, "{fulfilled}");
    harness.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and DURABLE_NATS_LIVE_REQUIRED=1"]
async fn connect_refusal_uses_the_same_version_fence() -> anyhow::Result<()> {
    if !live_required() {
        eprintln!("skipping; set DURABLE_NATS_LIVE_REQUIRED=1");
        return Ok(());
    }
    let harness = Harness::start().await?;
    let origin = "version-live-connect";
    let client = reqwest::Client::new();
    let created: Value = client
        .post(format!(
            "http://{}/durable_nats.v1.PromiseService/Create",
            harness.http_addr
        ))
        .json(&json!({
            "origin": origin,
            "id": "run",
            "timeoutAt": chrono::Utc::now().timestamp_millis() + 120_000,
            "param": {},
            "tags": {
                "workflow:target": "nats://workers.main",
                "workflow:fn": "work",
                "workflow:fn-version": "v2"
            }
        }))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(created["promise"]["id"], "run", "{created}");

    let refused = client
        .post(format!(
            "http://{}/durable_nats.v1.TaskService/Acquire",
            harness.http_addr
        ))
        .json(&json!({
            "origin": origin,
            "id": "run",
            "version": 0,
            "pid": "connect-worker",
            "ttl": 30_000,
            "declaration": [{"function": "work", "version": "v1"}]
        }))
        .send()
        .await?;
    assert_eq!(refused.status().as_u16(), 409);
    let body: Value = refused.json().await?;
    assert!(
        body.to_string().contains("version_mismatch"),
        "connect refusal lost the typed reason: {body}"
    );

    let acquired: Value = client
        .post(format!(
            "http://{}/durable_nats.v1.TaskService/Acquire",
            harness.http_addr
        ))
        .json(&json!({
            "origin": origin,
            "id": "run",
            "version": 0,
            "pid": "connect-worker",
            "ttl": 30_000,
            "declaration": [{"function": "work", "version": "v2"}]
        }))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(acquired["task"]["state"], "acquired", "{acquired}");
    assert_eq!(acquired["task"]["version"], 1, "{acquired}");
    harness.shutdown().await;
    Ok(())
}
