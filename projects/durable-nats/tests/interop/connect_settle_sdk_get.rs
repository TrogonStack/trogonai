//! Interop test 5: Connect-RPC settles, Rust SDK reads back settled state.
//!
//! Proves that a promise created and settled through the Connect-RPC HTTP
//! transport is immediately visible (with the correct settled state) when
//! read via the Rust SDK's NATS-backed promise client.
//!
//! Requires Docker. Marked `#[ignore]` so it is skipped by default. Run with:
//!
//!   cargo test --test connect_settle_sdk_get -- --ignored

use std::process::Stdio;
use std::time::Duration;

use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};

use tokio::sync::watch;
use trogon_nats::test_support::{published_port, start_tied};

/// Path to the durable-nats server binary. Built by the parent project's
/// `cargo build`.
const DURABLE_NATS_BIN: &str = env!("CARGO_MANIFEST_DIR", "missing CARGO_MANIFEST_DIR");

fn random_hex(n: usize) -> String {
    use rand::RngCore;
    let mut b = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

/// Resolve the path to the durable-nats binary from the project root.
fn bin_path() -> std::path::PathBuf {
    // tests/ is at <project_root>/tests/, so CARGO_MANIFEST_DIR is the project root.
    let manifest = std::path::Path::new(DURABLE_NATS_BIN);
    manifest.join("target").join("debug").join("durable-nats")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn connect_settle_sdk_get() -> anyhow::Result<()> {
    // ---- 1. Start NATS container -------------------------------------------
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::Duration {
                length: Duration::from_secs(3),
            })
            .with_cmd(["-js"])
    })
    .await
    .map_err(|e| anyhow::anyhow!("start NATS container: {e}"))?;

    let host_port = published_port(&container, 4222).await;

    let nats_url = format!("nats://127.0.0.1:{host_port}");

    // ---- 2. Connect & bootstrap -------------------------------------------
    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }
    .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    let js = async_nats::jetstream::new(nc.clone());

    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    // ---- 3. Pick a free port for Connect-RPC HTTP -------------------------
    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = http_listener.local_addr()?;
    drop(http_listener);

    // ---- 4. Spawn the NATS server in-process + Connect-RPC HTTP ----------
    let (tx, rx) = watch::channel(true);

    let nc_nats = nc.clone();
    let js_nats = js.clone();
    let nats_url_server = nats_url.clone();
    let rx_nats = rx.clone();
    tokio::spawn(async move {
        if let Err(e) = durable_nats::server::serve(
            rx_nats,
            nc_nats,
            js_nats,
            nats_url_server,
            durable_nats::protocol::TASK_RETRY_TTL,
            1,
            vec![],
            false,
        )
        .await
        {
            eprintln!("NATS serve error: {e}");
        }
    });

    let nc_http = nc.clone();
    let js_http = js.clone();
    let kv_http = kv.clone();
    let rx_http = rx.clone();
    tokio::spawn(async move {
        if let Err(e) = durable_nats::connectrpc::serve_connectrpc(
            http_addr,
            nc_http,
            js_http,
            kv_http,
            rx_http,
            durable_nats::protocol::TASK_RETRY_TTL,
        )
        .await
        {
            eprintln!("Connect-RPC serve error: {e}");
        }
    });

    tokio::time::sleep(Duration::from_millis(300)).await;

    // ---- 5. Also spawn a separate durable-nats NATS server process so the
    //         Rust SDK (which connects raw NATS) gets served.
    //         Actually both servers above share the same KV; the SDK sends
    //         raw NATS envelopes which are handled by the in-process NATS
    //         server; no extra binary needed.

    // ---- 6. Create promise via Connect-RPC --------------------------------
    let origin = format!("interop-{}", random_hex(4));
    let promise_id = format!("interop-5-{}", random_hex(6));
    let timeout_at = chrono::Utc::now().timestamp_millis() + 10 * 365 * 24 * 3600 * 1000_i64;

    let http_client = reqwest::Client::new();
    let create_url = format!("http://{}/durable_nats.v1.PromiseService/Create", http_addr);

    let create_resp = http_client
        .post(&create_url)
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({
            "origin": origin,
            "id": promise_id,
            "timeoutAt": timeout_at,
            "param": { "data": "", "headers": {} },
            "tags": {},
        }))
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Connect-RPC Create failed: {e}"))?;

    assert_eq!(
        create_resp.status().as_u16(),
        200,
        "expected HTTP 200 from Create"
    );

    // ---- 7. Settle (resolve) via Connect-RPC ------------------------------
    let settle_url = format!("http://{}/durable_nats.v1.PromiseService/Settle", http_addr);

    let settled_value = serde_json::json!({"data": "cmVzdWx0", "headers": {}});

    let settle_resp = http_client
        .post(&settle_url)
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({
            "origin": origin,
            "id": promise_id,
            "state": "resolved",
            "value": settled_value,
        }))
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Connect-RPC Settle failed: {e}"))?;

    let settle_status = settle_resp.status();
    let settle_body: serde_json::Value = settle_resp
        .json()
        .await
        .map_err(|e| anyhow::anyhow!("decode Settle response: {e}"))?;

    assert_eq!(
        settle_status.as_u16(),
        200,
        "Connect-RPC Settle expected HTTP 200; body: {settle_body}"
    );

    // ---- 8. Read back via Rust SDK ----------------------------------------
    // The Rust SDK sends raw NATS envelopes; it exercises the NATS-layer
    // dispatch, which reads the same KV store the Connect-RPC path wrote to.
    let bin = bin_path();
    if !bin.exists() {
        anyhow::bail!(
            "durable-nats binary not found at {}; run `cargo build` first",
            bin.display()
        );
    }

    // Spawn the server binary pointing at the container so the Rust SDK
    // subprocess can connect. The in-process server already owns the stream;
    // we use the subprocess CLI (promises get) which doesn't need its own server.
    let output = tokio::process::Command::new(&bin)
        .args([
            "promises",
            "get",
            &promise_id,
            "--nats-url",
            &nats_url,
            "--origin",
            &origin,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| anyhow::anyhow!("spawn CLI promises get: {e}"))?;

    let cli_stdout = String::from_utf8_lossy(&output.stdout);
    let cli_stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        anyhow::bail!(
            "CLI `promises get` failed (exit {:?}):\nstdout: {cli_stdout}\nstderr: {cli_stderr}",
            output.status.code()
        );
    }

    // The CLI pretty-prints the full envelope to stdout.
    let cli_json: serde_json::Value = serde_json::from_str(&cli_stdout)
        .map_err(|e| anyhow::anyhow!("parse CLI output as JSON: {e}\noutput: {cli_stdout}"))?;

    // ---- 9. Assert --------------------------------------------------------
    let returned_id = cli_json["data"]["promise"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("data.promise.id missing in CLI output: {cli_json}"))?;
    assert_eq!(
        returned_id, promise_id,
        "SDK read promise id mismatch: got {returned_id}, want {promise_id}"
    );

    let state = cli_json["data"]["promise"]["state"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("data.promise.state missing in CLI output: {cli_json}"))?;
    assert_eq!(
        state, "resolved",
        "settled promise should be resolved; got {state}"
    );

    // ---- 10. Shutdown -----------------------------------------------------
    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);

    Ok(())
}
