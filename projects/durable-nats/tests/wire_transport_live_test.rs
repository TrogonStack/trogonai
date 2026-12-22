//! Live transport check for the pinned vectors in
//! `conformance/transport_vectors.json`.
//!
//! The offline test proves the corpus against `dispatch`. This test sends the
//! same operations to a real NATS server and a real Connect-RPC listener and
//! checks that the public transports produce the recorded outcomes.
//!
//! Requires Docker:
//!
//!   cargo test --test wire_transport_live_test -- --ignored --test-threads=1

use std::time::Duration;

use async_nats::HeaderMap;
use durable_nats::protocol::VERSION;
use futures::StreamExt;
use serde_json::{json, Value as Json};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::{oneshot, watch};
use trogon_nats::test_support::{published_port, start_tied};

fn fixture() -> Json {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("conformance/transport_vectors.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn random_hex(n: usize) -> String {
    use rand::RngCore;
    let mut bytes = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn send_nats(
    nc: &async_nats::Client,
    origin: &str,
    kind: &str,
    data: &Json,
) -> anyhow::Result<Json> {
    let subject = durable_nats::stream::publish_subject(origin);
    let inbox = nc.new_inbox();
    let mut sub = nc.subscribe(inbox.clone()).await?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    let request = json!({
        "kind": kind,
        "head": {
            "corrId": format!("live-{}", random_hex(6)),
            "version": VERSION,
            "workflow:origin": origin,
        },
        "data": data,
    });
    nc.publish_with_headers(subject, headers, serde_json::to_vec(&request)?.into())
        .await?;
    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("no NATS reply"))?;
    Ok(serde_json::from_slice(&msg.payload)?)
}

async fn post(
    client: &reqwest::Client,
    addr: std::net::SocketAddr,
    body: &Json,
) -> anyhow::Result<(u16, Json)> {
    let url = format!("http://{addr}/durable_nats.v1.PromiseService/Create");
    let resp = client.post(url).json(body).send().await?;
    let status = resp.status().as_u16();
    Ok((status, resp.json().await?))
}

fn promise_projection(promise: &Json) -> Json {
    let mut out = json!({
        "id": promise["id"],
        "state": promise["state"],
        "param": promise["param"],
        "tags": promise["tags"],
        "timeoutAt": promise["timeoutAt"],
    });
    if let Some(settled_at) = promise.get("settledAt") {
        out["settledAt"] = settled_at.clone();
    }
    out
}

fn normalize_proto_promise(mut p: Json) -> Json {
    let obj = p.as_object_mut().unwrap();
    for field in ["param", "value"] {
        let v = obj.entry(field.to_owned()).or_insert_with(|| json!({}));
        if let Some(o) = v.as_object_mut() {
            if o.get("data").and_then(|d| d.as_str()) == Some("") {
                o.remove("data");
            }
            if o.get("headers")
                .and_then(|h| h.as_object())
                .map(|m| m.is_empty())
                .unwrap_or(false)
            {
                o.remove("headers");
            }
        }
    }
    for field in ["timeoutAt", "createdAt", "settledAt"] {
        if let Some(v) = obj.get_mut(field) {
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.parse::<i64>() {
                    *v = json!(n);
                }
            }
        }
    }
    obj.entry("timeoutAt").or_insert_with(|| json!(0));
    obj.entry("createdAt").or_insert_with(|| json!(0));
    obj.entry("tags").or_insert_with(|| json!({}));
    promise_projection(&p)
}

fn live_timeout(value: &mut Json, fixture_future: i64, live_future: i64) {
    if value.get("timeoutAt").and_then(Json::as_i64) == Some(fixture_future) {
        value["timeoutAt"] = json!(live_future);
    }
}

fn expected_for_live(expected: &Json, fixture_future: i64, live_future: i64) -> Json {
    let mut expected = expected.clone();
    if expected.get("timeoutAt").and_then(Json::as_i64) == Some(fixture_future) {
        expected["timeoutAt"] = json!(live_future);
        expected["state"] = json!("pending");
    }
    expected
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn live_transports_match_pinned_vectors() -> anyhow::Result<()> {
    let fixture = fixture();
    let fixture_future = fixture["nowBase"].as_i64().unwrap() + 86_400_000;
    let live_future = chrono::Utc::now().timestamp_millis() + 86_400_000;
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let host_port = published_port(&container, 4222).await;
    let nats_url = format!("nats://127.0.0.1:{host_port}");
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
    let (nats_ready, nats_started) = oneshot::channel();
    let (http_ready, http_started) = oneshot::channel();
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
        Some(nats_ready),
    ));
    let http_server = tokio::spawn(durable_nats::connectrpc::serve_connectrpc_with_debug_flag(
        http_addr,
        nc.clone(),
        js,
        kv,
        shutdown_rx,
        durable_nats::debug::DebugMode::default(),
        durable_nats::protocol::TASK_RETRY_TTL,
        Some(http_ready),
    ));
    tokio::time::timeout(Duration::from_secs(10), nats_started).await??;
    tokio::time::timeout(Duration::from_secs(10), http_started).await??;

    let client = reqwest::Client::new();
    for case in fixture["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let original_id = case["data"]["id"].as_str().unwrap();

        let nats_origin = format!("live-nats-{id}");
        let nats_id = format!("{original_id}-nats");
        let mut nats_data = case["data"].clone();
        nats_data["id"] = json!(nats_id);
        live_timeout(&mut nats_data, fixture_future, live_future);
        let nats_resp = send_nats(
            &nc,
            &nats_origin,
            case["kind"].as_str().unwrap(),
            &nats_data,
        )
        .await?;
        assert_eq!(
            nats_resp["head"]["status"], case["nats"]["status"],
            "{id}: NATS status"
        );
        if let Some(expected_promise) = case["nats"].get("promise") {
            let mut expected = expected_for_live(expected_promise, fixture_future, live_future);
            expected["id"] = json!(nats_id);
            let actual = promise_projection(&nats_resp["data"]["promise"]);
            assert_eq!(actual, promise_projection(&expected), "{id}: NATS receipt");
        }

        let http_origin = format!("live-http-{id}");
        let http_id = format!("{original_id}-http");
        let mut body = case["httpBody"].clone();
        body["origin"] = json!(http_origin);
        body["id"] = json!(http_id);
        live_timeout(&mut body, fixture_future, live_future);
        let (http_status, http_body) = post(&client, http_addr, &body).await?;
        assert_eq!(
            http_status as i64,
            case["http"]["status"].as_i64().unwrap(),
            "{id}: HTTP status"
        );
        if let Some(expected_promise) = case["http"].get("promise") {
            let mut expected = expected_for_live(expected_promise, fixture_future, live_future);
            expected["id"] = json!(http_id);
            let actual = normalize_proto_promise(http_body["promise"].clone());
            assert_eq!(actual, promise_projection(&expected), "{id}: HTTP receipt");
        }
    }

    shutdown_tx.send(false)?;
    tokio::time::timeout(Duration::from_secs(10), nats_server).await???;
    tokio::time::timeout(Duration::from_secs(10), http_server).await???;
    Ok(())
}
