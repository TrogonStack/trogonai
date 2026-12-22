//! `versions check` end-to-end test against a real NATS container.
//!
//! Marked `#[ignore]` and requires Docker. Run with:
//!
//!   cargo test --test versions_check_test -- --include-ignored --test-threads=1

use std::process::Command;
use std::time::Duration;

use base64::Engine;
use futures::StreamExt;
use serde::Serialize;
use serde_json::value::RawValue;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::watch;
use trogon_nats::test_support::{published_port, start_tied};

const BINARY: &str = env!("CARGO_BIN_EXE_durable-nats");

// ---------------------------------------------------------------------------
// Shared setup helper
// ---------------------------------------------------------------------------

struct TestServer {
    nats_url: String,
    nc: async_nats::Client,
    _container: testcontainers::ContainerAsync<GenericImage>,
    _shutdown_tx: watch::Sender<bool>,
}

async fn start_server() -> anyhow::Result<TestServer> {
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
    let js = async_nats::jetstream::new(nc.clone());

    durable_nats::stream::ensure_stream(&js, 1).await?;

    let (shutdown_tx, shutdown_rx) = watch::channel(true);
    let nc_server = nc.clone();
    let js_server = js.clone();
    let nats_url_server = nats_url.clone();

    tokio::spawn(async move {
        if let Err(e) = durable_nats::server::serve(
            shutdown_rx,
            nc_server,
            js_server,
            nats_url_server,
            durable_nats::protocol::TASK_RETRY_TTL,
            1,
            vec![],
            false,
        )
        .await
        {
            eprintln!("serve error: {e}");
        }
    });

    // Allow the server consumer to be ready.
    tokio::time::sleep(Duration::from_millis(300)).await;

    Ok(TestServer {
        nats_url,
        nc,
        _container: container,
        _shutdown_tx: shutdown_tx,
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Wire types for direct NATS sends (needed to bootstrap state that the CLI
// cannot currently set up due to the clientAction/RawRequest format mismatch).
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct NatsHead {
    #[serde(rename = "corrId")]
    corr_id: String,
    version: String,
    #[serde(rename = "workflow:origin")]
    origin: String,
}

#[derive(Serialize)]
struct NatsEnvelope {
    kind: String,
    head: NatsHead,
    data: Box<RawValue>,
}

fn new_corr_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

/// Send a raw envelope over NATS and return the parsed JSON reply.
async fn nats_send(
    nc: &async_nats::Client,
    origin: &str,
    kind: &str,
    payload: &impl Serialize,
) -> anyhow::Result<serde_json::Value> {
    let data_bytes = serde_json::to_vec(payload)?;
    let raw = RawValue::from_string(String::from_utf8(data_bytes)?)?;

    let env = NatsEnvelope {
        kind: kind.to_owned(),
        head: NatsHead {
            corr_id: new_corr_id(),
            version: durable_nats::protocol::VERSION.to_owned(),
            origin: origin.to_owned(),
        },
        data: raw,
    };
    let body = serde_json::to_vec(&env)?;

    let inbox = nc.new_inbox();
    let mut sub = nc.subscribe(inbox.clone()).await?;

    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());

    let subject = durable_nats::stream::publish_subject(origin);
    nc.publish_with_headers(subject, headers, body.into())
        .await?;

    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .map_err(|_| anyhow::anyhow!("reply timeout"))?
        .ok_or_else(|| anyhow::anyhow!("subscription closed before reply"))?;

    let val: serde_json::Value = serde_json::from_slice(&msg.payload)?;
    Ok(val)
}

// ---------------------------------------------------------------------------

const ORIGIN: &str = "versions";
const CHANGE: &str = "ship-v2";

fn cli(nats_url: &str, args: &[&str]) -> std::process::Output {
    Command::new(BINARY)
        .args(args)
        .arg("--nats-url")
        .arg(nats_url)
        .arg("--origin")
        .arg(ORIGIN)
        .output()
        .unwrap_or_else(|e| panic!("failed to run binary: {e}"))
}

fn encode_version(v: u64) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
}

fn create_run(nats_url: &str, id: &str) {
    let out = cli(
        nats_url,
        &[
            "promises",
            "create",
            id,
            "--timeout",
            "87600h",
            "--tag",
            "workflow:target=poll://any@versions",
            "--tag",
            "workflow:fn=order",
        ],
    );
    assert!(
        out.status.success(),
        "create run {id}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn create_marker(nats_url: &str, run: &str, version: u64) {
    let id = format!("{run}/version/{CHANGE}");
    let out = cli(
        nats_url,
        &[
            "promises",
            "create",
            &id,
            "--timeout",
            "87600h",
            "--param-data",
            &encode_version(version),
            "--tag",
            &format!("workflow:version={CHANGE}"),
        ],
    );
    assert!(
        out.status.success(),
        "create marker {id}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn settle(server: &TestServer, id: &str, value: Option<u64>) -> anyhow::Result<()> {
    let data = match value {
        Some(v) => {
            serde_json::json!({"id": id, "state": "resolved", "value": {"data": encode_version(v)}})
        }
        None => serde_json::json!({"id": id, "state": "resolved", "value": {"data": ""}}),
    };
    let reply = nats_send(&server.nc, ORIGIN, "promise.settle", &data).await?;
    assert_eq!(
        reply["head"]["status"].as_i64(),
        Some(200),
        "settle {id}: {reply}"
    );
    Ok(())
}

fn check(nats_url: &str, extra: &[&str]) -> (Option<i32>, serde_json::Value) {
    let mut args = vec!["versions", "check", CHANGE, "--json"];
    args.extend_from_slice(extra);
    let out = cli(nats_url, &args);
    let stdout = std::str::from_utf8(&out.stdout).expect("stdout is utf-8");
    let report = serde_json::from_str(stdout)
        .unwrap_or_else(|e| panic!("report is not JSON: {e}\nstdout: {stdout}"));
    (out.status.code(), report)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn versions_check_end_to_end() -> anyhow::Result<()> {
    let server = start_server().await?;
    let nats = &server.nats_url;

    create_run(nats, "r1");
    create_marker(nats, "r1", 0);
    settle(&server, "r1/version/ship-v2", Some(0)).await?;

    let (code, report) = check(nats, &[]);
    assert_eq!(code, Some(2), "pending run decided 0 blocks: {report}");
    assert_eq!(report["zero_branch_removable"], false);
    assert_eq!(report["blockers"][0]["run_id"], "r1");
    assert_eq!(
        report["blockers"][0]["reason"]["kind"],
        "marker_decided_old_code"
    );

    settle(&server, "r1", None).await?;
    let (code, report) = check(nats, &[]);
    assert_eq!(code, Some(0), "settled run no longer blocks: {report}");
    assert_eq!(report["call_removable"], true);

    create_run(nats, "r2");
    let (code, report) = check(nats, &[]);
    assert_eq!(
        code,
        Some(2),
        "unmarked pending run without cutoff blocks: {report}"
    );
    assert_eq!(
        report["blockers"][0]["reason"]["kind"],
        "unmarked_without_cutoff"
    );

    let (code, report) = check(nats, &["--since", "0"]);
    assert_eq!(
        code,
        Some(0),
        "--since before the run lets it pass: {report}"
    );
    assert_eq!(report["cutoff"]["kind"], "explicit");

    create_marker(nats, "r2", 1);
    settle(&server, "r2/version/ship-v2", Some(1)).await?;
    let (code, report) = check(nats, &[]);
    assert_eq!(
        code,
        Some(0),
        "pending run on the new version is safe: {report}"
    );
    assert_eq!(report["cutoff"]["kind"], "first_new_version_marker");
    assert_eq!(
        report["call_removable"], false,
        "a pending run still holds a marker: {report}"
    );
    assert_eq!(report["pending_runs_with_marker"][0], "r2");

    let (code, report) = check(nats, &["--fn", "other"]);
    assert_eq!(code, Some(0), "no pending run of that function: {report}");
    assert_eq!(report["call_removable"], true);

    let human = cli(nats, &["versions", "check", CHANGE]);
    assert_eq!(human.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&human.stdout).contains("SAFE to remove the 0 branch"));

    Ok(())
}
