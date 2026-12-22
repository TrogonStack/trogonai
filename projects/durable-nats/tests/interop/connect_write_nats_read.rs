//! NATS and Connect must agree on pending and settled promises across engine replacement.
//!
//! Requires Docker. Marked `#[ignore]` so it is skipped by default. Run with:
//!
//!   cargo test --test connect_write_nats_read -- --ignored

#[path = "../lifecycle_model/mod.rs"]
pub mod lifecycle_model;

use lifecycle_model::{check, Event};
use std::time::{Duration, Instant};

use async_nats::{jetstream::kv::Store, HeaderMap};
use durable_nats::{clock::ServerClock, clock_sync::probe};
use futures::StreamExt;
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::process::{Child, Command};
use trogon_nats::test_support::{published_port, start_tied};

fn random_hex(n: usize) -> String {
    use rand::RngCore;
    let mut b = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn connect_write_nats_read() -> anyhow::Result<()> {
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await
    .map_err(|e| anyhow::anyhow!("start NATS container: {e}"))?;

    let host_port = published_port(&container, 4222).await;

    let nats_url = format!("nats://127.0.0.1:{host_port}");

    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }
    .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    let mut engine = start_engine(&nats_url).await?;
    let origin = format!("interop-{}", random_hex(4));
    let promise_id = format!("interop-1-{}", random_hex(6));
    let js = async_nats::jetstream::new(nc.clone());
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let now = probe(&kv, &ServerClock::new()).await?.server_millis;
    let deadline = now + 150_000;
    let body = json!({
        "id": promise_id, "timeoutAt": deadline,
        "param": { "data": "", "headers": {} }, "tags": {},
    });
    let created = engine.connect("Create", &origin, body).await?;
    let nats_reply = nats_at(
        &nc,
        &origin,
        "promise.get",
        json!({"id":promise_id}),
        Some(now + 200_000),
    )
    .await?;
    let pending = pending_promise(&promise_id, deadline);
    for reply in [created, nats_reply] {
        assert_eq!(projection(&reply["promise"]), pending);
    }
    engine
        .check_retained(&nc, &origin, &[&pending], false)
        .await?;

    let mut outcomes = Vec::new();
    for nats_first in [false, true] {
        let case = engine.create_timeout(&kv, 2_000).await?;
        let terminal = engine.wait_for_timeout(&nc, &kv, &case, nats_first).await?;
        engine
            .check_retained(&nc, &case.origin, &[&terminal], !nats_first)
            .await?;
        outcomes.push((case.origin, terminal, nats_first));
    }

    let (mut history, settled_at) = replay_terminal_read(&engine, &nc, deadline).await?;
    let winner = json!({
        "id":"p", "state":"resolved", "timeoutAt":deadline,
        "data":"winner", "headers":{}, "settledAt":settled_at, "settlementSeq":1
    });
    engine.check_retained(&nc, "race", &[&winner], true).await?;

    // Leave a live timer for the new process, alongside the retained outcomes.
    let live = engine.create_timeout(&kv, 10_000).await?;
    let before = pending_promise("p", live.deadline);
    engine
        .check_retained(&nc, &live.origin, &[&before], true)
        .await?;
    engine.child.kill().await?;
    let mut replacement = start_engine(&nats_url).await?;
    replacement
        .check_retained(&nc, &live.origin, &[&before], false)
        .await?;
    replacement
        .check_retained(&nc, &origin, &[&pending], true)
        .await?;
    for (origin, terminal, nats_first) in outcomes {
        replacement
            .check_retained(&nc, &origin, &[&terminal], nats_first)
            .await?;
    }
    let (req, reply) = envelopes(&nc, "race", "promise.get", json!({"id":"p"}), None).await?;
    history.push(Event::nats(9..=10, settled_at, &req, Some(&reply))?);
    check(&history, None)?;
    replacement
        .check_retained(&nc, "race", &[&winner], false)
        .await?;

    // Continue the same origin through the other writer after the recorded replay.
    let create = json!({"id":"q", "timeoutAt":deadline, "tags":{"workflow:external":"true"}});
    let created = nats(&nc, "race", "promise.create", create).await?;
    assert_eq!(
        projection(&created["promise"]),
        pending_promise("q", deadline)
    );
    let reject = json!({
        "id":"q", "state":"rejected",
        "value":{"data":"ZGVuaWVk", "headers":{"content-type":"text/plain"}}
    });
    let reply = nats(&nc, "race", "promise.settle", reject).await?;
    let rejected_at = reply["promise"]["settledAt"].as_i64().unwrap();
    assert!(rejected_at < deadline);
    let rejected = json!({
        "id":"q", "state":"rejected", "timeoutAt":deadline,
        "data":"ZGVuaWVk", "headers":{"content-type":"text/plain"},
        "settledAt":rejected_at, "settlementSeq":2
    });
    assert_eq!(projection(&reply["promise"]), rejected);
    replacement
        .check_retained(&nc, "race", &[&winner, &rejected], false)
        .await?;

    let expired = replacement.wait_for_timeout(&nc, &kv, &live, true).await?;
    replacement
        .check_retained(&nc, &live.origin, &[&expired], false)
        .await?;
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

struct TimeoutCase {
    origin: String,
    deadline: i64,
    earliest_reply: Instant,
}

fn pending_promise(id: &str, deadline: i64) -> Value {
    json!({
        "id": id, "state": "pending", "timeoutAt": deadline,
        "data": "", "headers": {}, "settledAt": null, "settlementSeq": null
    })
}

fn projection(p: &Value) -> Value {
    // Connect encodes 64-bit numbers as decimal strings. NATS uses JSON numbers.
    let number = |key: &str| match &p[key] {
        Value::String(s) => json!(s.parse::<u64>().unwrap()),
        other => other.clone(),
    };
    json!({
        "id": p["id"],
        "state": p["state"],
        "timeoutAt": number("timeoutAt"),
        "data": p["value"]["data"].as_str().unwrap_or_default(),
        "headers": p["value"]["headers"].as_object().cloned().unwrap_or_default(),
        "settledAt": number("settledAt"),
        "settlementSeq": number("settlementSeq")
    })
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
    let (_, reply) = envelopes(nc, origin, kind, data, supplied_time).await?;
    Ok(reply["data"].clone())
}

async fn envelopes(
    nc: &async_nats::Client,
    origin: &str,
    kind: &str,
    data: Value,
    supplied_time: Option<i64>,
) -> anyhow::Result<(Value, Value)> {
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
    Ok((request, reply))
}

// Replay the observable order of the minimized stale-read schedule. The
// simulator alone controls the paused CAS and selection of an old KV revision.
async fn replay_terminal_read(
    engine: &Engine,
    nc: &async_nats::Client,
    deadline: i64,
) -> anyhow::Result<(Vec<Event>, i64)> {
    let case: Value = serde_json::from_str(include_str!(
        "../fixtures/simulation/pipeline/terminal_read.json"
    ))?;
    assert_eq!(case["schedule"]["mode"], "Normal");
    assert!(case["expected"].is_null());
    assert_eq!(
        case["schedule"]["events"],
        json!([
            [1,"Create"], [3,{"Race":{"paused":0,"revision":2}}], [4,{"Read":{"revision":2}}]
        ])
    );
    let mut history = Vec::new();
    let create = json!({"id":"p", "timeoutAt":deadline, "tags":{"workflow:external":"true"}});
    let (req, reply) = envelopes(nc, "race", "promise.create", create, None).await?;
    let created_at = reply["data"]["promise"]["createdAt"].as_i64().unwrap();
    history.push(Event::nats(1..=2, created_at, &req, Some(&reply))?);

    // The Connect writer has a separate cache from the partition consumer.
    let settle = json!({"origin":"race", "id":"p","state":"resolved","value":{"data":"winner"}});
    let result = engine.connect("Settle", "race", settle.clone()).await?;
    let settled_at = projection(&result["promise"])["settledAt"]
        .as_i64()
        .unwrap();
    assert!(settled_at < deadline);
    history.push(Event::connect(
        3..=4,
        settled_at,
        "PromiseService/Settle",
        &settle,
        Some((200, &result)),
    )?);
    for (start, kind, data) in [
        (5, "promise.settle", json!({"id":"p","state":"rejected"})),
        (7, "promise.get", json!({"id":"p"})),
    ] {
        let (req, reply) = envelopes(nc, "race", kind, data, None).await?;
        history.push(Event::nats(
            start..=start + 1,
            settled_at,
            &req,
            Some(&reply),
        )?);
    }
    check(&history, None)?;
    Ok((history, settled_at))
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

    async fn create_timeout(&self, kv: &Store, delay_ms: u64) -> anyhow::Result<TimeoutCase> {
        let origin = format!("timeout-{}", random_hex(6));
        // The broker stamp falls after the start of the probe and is truncated
        // to milliseconds. Bound the first reply independently of settledAt.
        let started = Instant::now();
        let now = probe(kv, &ServerClock::new()).await?.server_millis;
        let deadline = now + i64::try_from(delay_ms)?;
        let earliest_reply = started + Duration::from_millis(delay_ms - 1);
        let create = json!({"id":"p", "timeoutAt":deadline});
        let reply = self.connect("Create", &origin, create).await?;
        assert_eq!(
            projection(&reply["promise"]),
            pending_promise("p", deadline)
        );
        Ok(TimeoutCase {
            origin,
            deadline,
            earliest_reply,
        })
    }

    async fn wait_for_timeout(
        &self,
        nc: &async_nats::Client,
        kv: &Store,
        case: &TimeoutCase,
        nats_first: bool,
    ) -> anyhow::Result<Value> {
        let pending = pending_promise("p", case.deadline);
        let expected = json!({
            "id":"p", "state":"rejected_timedout", "timeoutAt":case.deadline,
            "data":"", "headers":{}, "settledAt":case.deadline, "settlementSeq":1
        });
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let get = json!({"id":"p"});
                let reply = if nats_first {
                    nats(nc, &case.origin, "promise.get", get).await?
                } else {
                    self.connect("Get", &case.origin, get).await?
                };
                let received = Instant::now();
                let promise = projection(&reply["promise"]);
                if promise["state"] != "pending" {
                    assert!(
                        received >= case.earliest_reply,
                        "early timeout reply: {reply}"
                    );
                    assert_eq!(promise, expected);
                    let broker_now = probe(kv, &ServerClock::new()).await?.server_millis;
                    assert!(
                        broker_now >= case.deadline,
                        "broker time {broker_now}, reply {reply}"
                    );
                    return anyhow::Ok(expected);
                }
                assert_eq!(promise, pending);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await?
    }

    async fn check_retained(
        &self,
        nc: &async_nats::Client,
        origin: &str,
        expected: &[&Value],
        nats_first: bool,
    ) -> anyhow::Result<()> {
        for raw in [nats_first, !nats_first] {
            for promise in expected {
                let get = json!({"id":promise["id"]});
                let single = if raw {
                    nats(nc, origin, "promise.get", get).await?
                } else {
                    self.connect("Get", origin, get).await?
                };
                assert_eq!(&projection(&single["promise"]), *promise);
            }
            let search = json!({"limit":10});
            let list = if raw {
                nats(nc, origin, "promise.search", search).await?
            } else {
                self.connect("Search", origin, search).await?
            };
            let rows = list["promises"].as_array().unwrap();
            assert_eq!(rows.len(), expected.len());
            for (row, promise) in rows.iter().zip(expected) {
                assert_eq!(&projection(row), *promise);
            }
        }
        for promise in expected {
            let inspection = nats(nc, origin, "run.inspect", json!({"id":promise["id"]})).await?;
            for key in ["id", "state", "timeoutAt"] {
                assert_eq!(inspection["root"][key], promise[key], "{inspection}");
            }
            let reason = &inspection["reason"];
            let outcome = match promise["state"].as_str().unwrap() {
                "pending" => {
                    assert_ne!(reason["kind"], "terminal");
                    assert!(reason["outcome"].is_null());
                    continue;
                }
                "rejected_timedout" => "timed_out",
                state => state,
            };
            assert_eq!(reason["kind"], "terminal");
            assert_eq!(reason["authority"], "authoritative");
            assert_eq!(reason["outcome"], outcome);
        }
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn unavailable_clock_defers_nats_and_rejects_connect_until_a_probe_arrives(
) -> anyhow::Result<()> {
    use durable_nats::{debug::DebugMode, protocol::TASK_RETRY_TTL, stream};
    use tokio::sync::{oneshot, watch};

    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let url = format!("nats://127.0.0.1:{port}");
    let nc = {
        let __nats_address = &url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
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
        url.clone(),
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

    // Reattach the consumer to this same retained bucket after a missed stop.
    check_reattached_watcher(&kv, nc.clone(), js, url).await
}

async fn check_reattached_watcher(
    kv: &Store,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    url: String,
) -> anyhow::Result<()> {
    use durable_nats::{debug::DebugMode, protocol::TASK_RETRY_TTL, server, stream};
    use tokio::sync::{oneshot, watch};

    // Recreate the gap between losing a watch and attaching its replacement.
    // The process remembers debug.start, but debug.stop committed in the gap.
    let mode = DebugMode::default();
    kv.put(stream::DEBUG_KEY, "1".into()).await?;
    mode.set(true);
    kv.delete(stream::DEBUG_KEY).await?;
    let (stop, rx) = watch::channel(true);
    let (ready, started) = oneshot::channel();
    let serving = tokio::spawn(server::serve_with_debug_flag(
        rx,
        nc,
        js,
        url,
        TASK_RETRY_TTL,
        1,
        vec![],
        true,
        mode.clone(),
        Some(ready),
    ));
    tokio::time::timeout(Duration::from_secs(10), started).await??;
    let released = tokio::time::timeout(Duration::from_secs(3), async {
        while mode.is_active() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    stop.send(false)?;
    tokio::time::timeout(Duration::from_secs(10), serving).await???;
    assert!(
        released,
        "missed debug.stop still blocks publication after watch reattachment"
    );
    Ok(())
}
