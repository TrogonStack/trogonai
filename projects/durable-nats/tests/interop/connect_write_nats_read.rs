//! Interop test 1: Connect-RPC writes, NATS reads.
//!
//! Proves that a promise created via the Connect-RPC HTTP transport is
//! immediately visible through the raw NATS wire protocol.
//!
//! Requires Docker. Marked `#[ignore]` so it is skipped by default. Run with:
//!
//!   cargo test --test connect_write_nats_read -- --ignored

use std::time::Duration;

use async_nats::HeaderMap;
use futures::StreamExt;
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    runners::AsyncRunner,
    GenericImage, ImageExt,
};
use tokio::process::{Child, Command};

fn random_hex(n: usize) -> String {
    use rand::RngCore;
    let mut b = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn connect_write_nats_read() -> anyhow::Result<()> {
    let container = GenericImage::new("nats", "2.14.6")
        .with_exposed_port(4222.tcp())
        .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
        .with_cmd(["-js"])
        .start()
        .await
        .map_err(|e| anyhow::anyhow!("start NATS container: {e}"))?;

    let host_port = container
        .get_host_port_ipv4(4222)
        .await
        .map_err(|e| anyhow::anyhow!("get host port: {e}"))?;

    let nats_url = format!("nats://127.0.0.1:{host_port}");

    let nc = async_nats::connect(&nats_url)
        .await
        .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    let mut engine = start_engine(&nats_url).await?;
    let origin = format!("interop-{}", random_hex(4));
    let promise_id = format!("interop-1-{}", random_hex(6));
    let now = chrono::Utc::now().timestamp_millis();
    let body = json!({
        "id": promise_id, "timeoutAt": now + 150_000,
        "param": { "data": "", "headers": {} }, "tags": {},
    });
    let created = engine.connect("Create", &origin, body).await?;
    let get = json!({"id":promise_id});
    let nats_reply = nats_at(
        &nc,
        &origin,
        "promise.get",
        get.clone(),
        Some(now + 200_000),
    )
    .await?;
    let readback = engine.connect("Get", &origin, get).await?;
    for reply in [created, nats_reply, readback.clone()] {
        let promise = &reply["promise"];
        assert_eq!(promise["id"], promise_id);
        assert_eq!(promise["state"], "pending");
        assert!(promise["settledAt"].is_null());
        assert!(promise["settlementSeq"].is_null());
    }

    let mut outcomes = Vec::new();
    for nats_first in [false, true] {
        let origin = format!("timeout-{}", random_hex(6));
        let deadline = chrono::Utc::now().timestamp_millis() + 2_000;
        let create = json!({"id":"p", "timeoutAt":deadline});
        let pending = engine.connect("Create", &origin, create).await?;
        assert_eq!(pending["promise"]["state"], "pending");
        let get = json!({"id":"p"});
        let first = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let reply = if nats_first {
                    nats(&nc, &origin, "promise.get", get.clone()).await?
                } else {
                    engine.connect("Get", &origin, get.clone()).await?
                };
                let promise = &reply["promise"];
                if promise["state"] != "pending" {
                    break anyhow::Ok(projection(promise));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await??;
        assert_eq!(
            first,
            json!(["p", "rejected_timedout", "", {}, deadline, 1])
        );
        engine
            .check_retained(&nc, &origin, &first, !nats_first)
            .await?;
        outcomes.push((origin, first, nats_first));
    }
    engine.child.kill().await?;
    let mut replacement = start_engine(&nats_url).await?;
    let expected = projection(&readback["promise"]);
    for promise in [
        replacement
            .connect("Get", &origin, json!({"id":promise_id}))
            .await?,
        nats(&nc, &origin, "promise.get", json!({"id":promise_id})).await?,
    ] {
        assert_eq!(projection(&promise["promise"]), expected);
    }
    for (origin, first, nats_first) in outcomes {
        replacement
            .check_retained(&nc, &origin, &first, nats_first)
            .await?;
    }
    replacement.child.kill().await?;
    Ok(())
}

struct Engine {
    child: Child,
    addr: std::net::SocketAddr,
    client: reqwest::Client,
}

async fn start_engine(url: &str) -> anyhow::Result<Engine> {
    let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_durable-nats"))
        .args([
            "connect-serve",
            "--nats-url",
            url,
            "--http-addr",
            &addr.to_string(),
            "--partitions",
            "1",
        ])
        .kill_on_drop(true)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            anyhow::ensure!(child.try_wait()?.is_none(), "engine exited before startup");
            let info = client
                .post(format!("http://{addr}/durable_nats.v1.EngineService/Info"))
                .json(&json!({}))
                .send()
                .await;
            if info.is_ok_and(|r| r.status().is_success()) {
                break anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    Ok(Engine {
        child,
        addr,
        client,
    })
}

fn projection(p: &Value) -> Value {
    let number = |key: &str| {
        p[key]
            .as_u64()
            .or_else(|| p[key].as_str()?.parse::<u64>().ok())
    };
    json!([
        p["id"],
        p["state"],
        p["value"]["data"].as_str().unwrap_or_default(),
        p["value"]["headers"]
            .as_object()
            .cloned()
            .unwrap_or_default(),
        number("settledAt"),
        number("settlementSeq")
    ])
}

async fn nats(
    nc: &async_nats::Client,
    origin: &str,
    kind: &str,
    data: Value,
) -> anyhow::Result<Value> {
    nats_at(nc, origin, kind, data, None).await
}

async fn nats_at(
    nc: &async_nats::Client,
    origin: &str,
    kind: &str,
    data: Value,
    supplied_time: Option<i64>,
) -> anyhow::Result<Value> {
    let inbox = nc.new_inbox();
    let mut sub = nc.subscribe(inbox.clone()).await?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    let mut head = json!({
        "corrId":random_hex(16),
        "version":durable_nats::protocol::VERSION,
        "workflow:origin":origin
    });
    if let Some(time) = supplied_time {
        head["workflow:debug_time"] = json!(time);
    }
    let request = json!({"kind":kind,"head":head,"data":data});
    nc.publish_with_headers(
        durable_nats::stream::publish_subject(origin),
        headers,
        serde_json::to_vec(&request)?.into(),
    )
    .await?;
    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing reply"))?;
    let reply: Value = serde_json::from_slice(&msg.payload)?;
    assert_eq!(reply["head"]["status"], 200, "{reply}");
    Ok(reply["data"].clone())
}

impl Engine {
    async fn connect(&self, op: &str, origin: &str, mut data: Value) -> anyhow::Result<Value> {
        data["origin"] = json!(origin);
        let url = format!("http://{}/durable_nats.v1.PromiseService/{op}", self.addr);
        Ok(self
            .client
            .post(url)
            .json(&data)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn check_retained(
        &self,
        nc: &async_nats::Client,
        origin: &str,
        expected: &Value,
        nats_first: bool,
    ) -> anyhow::Result<()> {
        for raw in [nats_first, !nats_first] {
            let get = json!({"id":"p"});
            let search = json!({"limit":10});
            let (single, list) = if raw {
                (
                    nats(nc, origin, "promise.get", get).await?,
                    nats(nc, origin, "promise.search", search).await?,
                )
            } else {
                (
                    self.connect("Get", origin, get).await?,
                    self.connect("Search", origin, search).await?,
                )
            };
            assert_eq!(&projection(&single["promise"]), expected);
            assert_eq!(list["promises"].as_array().unwrap().len(), 1);
            assert_eq!(&projection(&list["promises"][0]), expected);
        }
        let inspection = nats(nc, origin, "run.inspect", json!({"id":"p"})).await?;
        assert_eq!(inspection["root"]["id"], expected[0]);
        assert_eq!(inspection["root"]["state"], expected[1]);
        assert_eq!(inspection["root"]["timeoutAt"], expected[4]);
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn unavailable_clock_defers_nats_and_rejects_connect_until_a_probe_arrives(
) -> anyhow::Result<()> {
    use durable_nats::{clock::ServerClock, debug::DebugMode, protocol::TASK_RETRY_TTL, stream};
    use tokio::sync::{oneshot, watch};

    let container = GenericImage::new("nats", "2.14.6")
        .with_exposed_port(4222.tcp())
        .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
        .with_cmd(["-js"])
        .start()
        .await?;
    let port = container.get_host_port_ipv4(4222).await?;
    let url = format!("nats://127.0.0.1:{port}");
    let nc = async_nats::connect(&url).await?;
    let js = async_nats::jetstream::new(nc.clone());
    stream::ensure_stream(&js, 1).await?;
    let kv = stream::ensure_kv(&js).await?;
    let clock = ServerClock::process();
    // Hold the single sync slot so both real servers wait for our probe.
    let _sync = clock.begin_sync().unwrap();
    assert_eq!(clock.deadline_now(), None);
    let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let (stop, rx) = watch::channel(true);
    let (nats_ready, started) = oneshot::channel();
    let (http_ready, listening) = oneshot::channel();
    let server = tokio::spawn(durable_nats::server::serve_with_debug_flag(
        rx.clone(),
        nc.clone(),
        js.clone(),
        url,
        TASK_RETRY_TTL,
        1,
        vec![],
        false,
        DebugMode::default(),
        Some(nats_ready),
    ));
    let http = tokio::spawn(durable_nats::connectrpc::serve_connectrpc_with_debug_flag(
        addr,
        nc.clone(),
        js.clone(),
        kv.clone(),
        rx,
        DebugMode::default(),
        TASK_RETRY_TTL,
        Some(http_ready),
    ));
    let limit = Duration::from_secs(10);
    tokio::time::timeout(limit, started).await??;
    tokio::time::timeout(limit, listening).await??;

    let origin = "clock-admission";
    let endpoint = format!("http://{addr}/durable_nats.v1.PromiseService/Create");
    let client = reqwest::Client::builder().timeout(limit).build()?;
    let deadline = chrono::Utc::now().timestamp_millis() + 150_000;
    let body = json!({"origin":origin,"id":"connect","timeoutAt":deadline});
    let rejected = client.post(&endpoint).json(&body).send().await?;
    assert_eq!(rejected.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(rejected.json::<Value>().await?["code"], "unavailable");

    let mut consumer: async_nats::jetstream::consumer::PullConsumer = js
        .get_stream(stream::STREAM_NAME)
        .await?
        .get_consumer("workflow-consumer-0")
        .await
        .map_err(anyhow::Error::from_boxed)?;
    let sent = tokio::time::Instant::now();
    let request = nats(
        &nc,
        origin,
        "promise.create",
        json!({"id":"nats","timeoutAt":deadline}),
    );
    tokio::pin!(request);
    let redelivery = async {
        loop {
            let info = consumer.info().await.map_err(|e| anyhow::anyhow!("{e}"))?;
            if info.num_redelivered > 0 {
                assert_eq!(info.num_ack_pending, 1);
                assert!(sent.elapsed() >= durable_nats::constants::REQUEST_REDELIVERY_DELAY);
                break anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        reply = &mut request => panic!("reply before clock recovery: {reply:?}"),
        result = tokio::time::timeout(limit, redelivery) => result??,
    }
    let key = durable_nats::store::kv_key(origin);
    assert!(kv.entry(&key).await?.is_none());
    clock.observe_probe(durable_nats::clock_sync::probe(&kv, &clock).await?);
    let accepted = request.await?;
    assert_eq!(accepted["promise"]["state"], "pending");
    let retry = client
        .post(&endpoint)
        .json(&body)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(retry.json::<Value>().await?["promise"]["state"], "pending");
    let (state, _) = durable_nats::store::load_state_direct(&kv, origin)
        .await?
        .unwrap();
    assert!(state.promises["connect"].is_pending());
    assert!(state.promises["nats"].is_pending());
    stop.send(false)?;
    tokio::time::timeout(limit, server).await???;
    tokio::time::timeout(limit, http).await???;
    Ok(())
}
