//! Archives and deletes a run through the CLI against a real broker, and reads
//! it back over NATS and Connect.
//!
//! Requires Docker. Run with:
//!   cargo test --locked --test run_archive_live_test -- --ignored

use std::time::Duration;

use futures::StreamExt;
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::{oneshot, watch};
use trogon_nats::test_support::{published_port, start_tied};

const ORIGIN: &str = "archive-live";

struct Client {
    nats_url: String,
    nc: async_nats::Client,
    http: reqwest::Client,
    http_base: String,
}

impl Client {
    async fn ok(&self, kind: &str, data: Value) -> Value {
        let inbox = self.nc.new_inbox();
        let mut replies = self.nc.subscribe(inbox.clone()).await.unwrap();
        let mut headers = async_nats::HeaderMap::new();
        headers.insert("Workflow-Reply-To", inbox.as_str());
        let request = json!({
            "kind": kind,
            "head": {
                "corrId": "c",
                "version": durable_nats::protocol::VERSION,
                "workflow:origin": ORIGIN,
            },
            "data": data,
        });
        self.nc
            .publish_with_headers(
                durable_nats::stream::publish_subject(ORIGIN),
                headers,
                request.to_string().into(),
            )
            .await
            .unwrap();
        let message = tokio::time::timeout(Duration::from_secs(20), replies.next())
            .await
            .unwrap()
            .unwrap();
        let reply: Value = serde_json::from_slice(&message.payload).unwrap();
        assert_eq!(reply["head"]["status"], 200, "{kind}: {reply}");
        reply["data"].clone()
    }

    async fn post(&self, method: &str, mut body: Value) -> (u16, Value) {
        body["origin"] = json!(ORIGIN);
        let response = self
            .http
            .post(format!(
                "{}/durable_nats.v1.PromiseService/{method}",
                self.http_base
            ))
            .json(&body)
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.json().await.unwrap())
    }

    async fn cli(&self, args: &[&str]) -> Result<Value, String> {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_durable-nats"))
            .args(args)
            .args(["--nats-url", &self.nats_url, "--origin", ORIGIN])
            .output()
            .await
            .unwrap();
        if !output.status.success() {
            return Err(String::from_utf8(output.stderr).unwrap());
        }
        Ok(serde_json::from_slice(&output.stdout).unwrap_or(Value::Null))
    }

    async fn capture(&self, directory: &std::path::Path, name: &str) -> Result<Value, String> {
        let path = directory.join(name);
        self.cli(&[
            "wasm-capture",
            "--run",
            "run",
            "--output",
            path.to_str().unwrap(),
        ])
        .await?;
        let mut capture: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        // Archiving is itself a new origin revision.
        capture.as_object_mut().unwrap().remove("revision");
        Ok(capture)
    }
}

async fn archive_objects(kv: &async_nats::jetstream::kv::Store) -> usize {
    kv.keys()
        .await
        .unwrap()
        .filter(|key| {
            std::future::ready(
                key.as_ref()
                    .is_ok_and(|key| key.starts_with("blob.archive.")),
            )
        })
        .count()
        .await
}

fn without_observation_time(mut inspection: Value) -> Value {
    inspection.as_object_mut().unwrap().remove("observedAt");
    inspection
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn an_archived_run_reads_and_captures_as_before_until_it_is_deleted() -> anyhow::Result<()> {
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nats_url = format!("nats://127.0.0.1:{port}");
    let nc = trogon_nats::test_support::connect_nats_when_ready!(&nats_url)?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = listener.local_addr()?;
    drop(listener);
    let (_shutdown_tx, shutdown_rx) = watch::channel(true);
    let (nats_ready_tx, nats_ready_rx) = oneshot::channel();
    let (http_ready_tx, http_ready_rx) = oneshot::channel();
    tokio::spawn(durable_nats::server::serve_with_debug_flag(
        shutdown_rx.clone(),
        nc.clone(),
        js.clone(),
        nats_url.clone(),
        durable_nats::protocol::TASK_RETRY_TTL,
        1,
        vec![],
        false,
        durable_nats::debug::DebugMode::default(),
        Some(nats_ready_tx),
    ));
    tokio::spawn(durable_nats::connectrpc::serve_connectrpc_with_debug_flag(
        http_addr,
        nc.clone(),
        js,
        kv.clone(),
        shutdown_rx,
        durable_nats::debug::DebugMode::default(),
        durable_nats::protocol::TASK_RETRY_TTL,
        Some(http_ready_tx),
    ));
    tokio::time::timeout(Duration::from_secs(10), nats_ready_rx).await??;
    tokio::time::timeout(Duration::from_secs(10), http_ready_rx).await??;
    let client = Client {
        nats_url,
        nc,
        http: reqwest::Client::new(),
        http_base: format!("http://{http_addr}"),
    };

    let timeout_at = chrono::Utc::now().timestamp_millis() + 3_600_000;
    let step = json!({
        "workflow:fn": "durable-nats:flush",
        "workflow:branch": "run",
        "workflow:parent": "run",
    });
    let nested = json!({"workflow:version": "nested", "workflow:parent": "run/1"});
    for (id, tags) in [
        (
            "run",
            json!({
                "workflow:fn": "wasm",
                "workflow:module": format!("sha256:{}", "a".repeat(64)),
            }),
        ),
        ("run/0", step.clone()),
        ("run/1", step.clone()),
        ("run/2", step),
        ("run/version/fraud", json!({"workflow:version": "fraud"})),
        ("run/1/version/nested", nested),
    ] {
        client
            .ok(
                "promise.create",
                json!({"id": id, "timeoutAt": timeout_at, "param": {}, "tags": tags}),
            )
            .await;
    }
    for id in [
        "run/0",
        "run/1",
        "run/2",
        "run/version/fraud",
        "run/1/version/nested",
        "run",
    ] {
        let data = id.repeat(3_000 / id.len());
        client
            .ok(
                "promise.settle",
                json!({"id": id, "state": "resolved", "value": {"data": data}}),
            )
            .await;
    }

    let journal = ["promises", "journal", "run", "--json"];
    let inspect = ["promises", "inspect", "run", "--json"];
    let directory = std::env::temp_dir().join(format!("run-archive-{}", std::process::id()));
    std::fs::create_dir_all(&directory)?;
    let live_journal = client.cli(&journal).await.unwrap();
    assert_eq!(live_journal["entries"].as_array().unwrap().len(), 3);
    assert_eq!(live_journal["versions"].as_array().unwrap().len(), 1);
    let live_inspection = without_observation_time(client.cli(&inspect).await.unwrap());
    let live_capture = client.capture(&directory, "live.json").await.unwrap();
    let child_journal = ["promises", "journal", "run/1", "--json"];
    let live_child_journal = client.cli(&child_journal).await.unwrap();
    assert_eq!(live_child_journal["versions"].as_array().unwrap().len(), 1);
    let live_child = client.post("Get", json!({"id": "run/1"})).await;
    assert_eq!(live_child.0, 200);

    let refused = client
        .cli(&["promises", "archive", "run", "--json"])
        .await
        .unwrap_err();
    assert!(
        refused.contains("is newer than the requested window"),
        "{refused}"
    );
    let archive = ["promises", "archive", "run", "--older-than", "0s", "--json"];
    let plan = client
        .cli(&[&archive[..], &["--dry-run"]].concat())
        .await
        .unwrap();
    assert_eq!(archive_objects(&kv).await, 0);
    let receipt = client.cli(&archive).await.unwrap();
    assert_eq!(receipt["archive"]["digest"], plan["archive"]["digest"]);
    assert_eq!(archive_objects(&kv).await, 1);
    let live = client.ok("promise.search", json!({})).await;
    assert_eq!(live["promises"].as_array().unwrap().len(), 1);

    assert_eq!(client.cli(&journal).await.unwrap(), live_journal);
    assert_eq!(
        client.cli(&child_journal).await.unwrap(),
        live_child_journal
    );
    assert_eq!(
        without_observation_time(client.cli(&inspect).await.unwrap()),
        live_inspection
    );
    assert_eq!(
        client.capture(&directory, "archived.json").await.unwrap(),
        live_capture,
        "an offline replay must see the same history"
    );
    assert_eq!(client.post("Get", json!({"id": "run/1"})).await, live_child);
    let late = json!({
        "id": "run/3",
        "timeoutAt": timeout_at,
        "param": {},
        "tags": {"workflow:parent": "run"},
    });
    let (status, refused) = client.post("Create", late).await;
    assert_eq!(status, 409, "{refused}");
    assert!(refused["message"]
        .as_str()
        .unwrap()
        .contains("run_archived"));

    let report = [
        "promises",
        "retention-report",
        "--older-than",
        "0s",
        "--json",
    ];
    let items = client.cli(&report).await.unwrap()["items"].clone();
    assert_eq!(items[0]["class"], "archived", "{items}");

    client
        .cli(&["promises", "delete-archive", "run", "--older-than", "0s"])
        .await
        .unwrap();
    assert_eq!(archive_objects(&kv).await, 0);
    assert!(client.cli(&journal).await.unwrap_err().contains("deleted"));
    let refused = client
        .capture(&directory, "deleted.json")
        .await
        .unwrap_err();
    assert!(refused.contains("deleted"), "{refused}");
    let (status, _) = client.post("Get", json!({"id": "run/1"})).await;
    assert_ne!(status, 200);
    assert_ne!(status, 404, "a deleted journal must not read as shorter");
    let root = client.ok("promise.get", json!({"id": "run"})).await;
    assert_eq!(root["promise"]["state"], "resolved");
    let items = client.cli(&report).await.unwrap()["items"].clone();
    assert_eq!(items[0]["class"], "deleted", "{items}");

    std::fs::remove_dir_all(directory)?;
    Ok(())
}
