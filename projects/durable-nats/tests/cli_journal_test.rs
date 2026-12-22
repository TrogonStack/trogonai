//! CLI end-to-end tests for `promises journal` and `promises runs`.
//!
//! Each test starts its own NATS JetStream container via testcontainers and an
//! in-process durable_nats server, then drives the binary. All tests are
//! `#[ignore]` and require Docker:
//!
//!   cargo test --test cli_journal_test -- --include-ignored --test-threads=1

use std::process::Command;
use std::time::Duration;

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
        _container: container,
        _shutdown_tx: shutdown_tx,
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------

fn cli(nats_url: &str, args: &[&str]) -> std::process::Output {
    Command::new(BINARY)
        .args(args)
        .arg("--nats-url")
        .arg(nats_url)
        .output()
        .unwrap_or_else(|e| panic!("failed to run binary: {e}"))
}

fn parse_stdout(output: &std::process::Output) -> serde_json::Value {
    let stdout = std::str::from_utf8(&output.stdout).expect("stdout is utf-8");
    serde_json::from_str(stdout)
        .unwrap_or_else(|e| panic!("failed to parse stdout as JSON: {e}\nstdout: {stdout}"))
}

fn create(nats: &str, id: &str, tags: &[&str]) {
    let mut args = vec!["promises", "create", id, "--origin", "j", "--timeout", "1h"];
    for t in tags {
        args.push("--tag");
        args.push(t);
    }
    let out = cli(nats, &args);
    assert!(
        out.status.success(),
        "create {id}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn stdout_text(out: &std::process::Output) -> String {
    String::from_utf8(out.stdout.clone()).expect("stdout is utf-8")
}

async fn seed(nats: &str) {
    create(nats, "run-1", &["workflow:fn=checkout"]);
    create(
        nats,
        "run-1/0",
        &["workflow:fn=charge", "workflow:parent=run-1"],
    );
    create(
        nats,
        "run-1/1",
        &["workflow:timer=true", "workflow:parent=run-1"],
    );
    create(
        nats,
        "run-1/version/fraud",
        &["workflow:version=fraud", "workflow:parent=run-1"],
    );
    create(
        nats,
        "run-1/inflight/0",
        &["workflow:marker=inflight", "workflow:parent=run-1"],
    );
    create(nats, "run-2", &["workflow:fn=checkout"]);
    create(nats, "run-3", &["workflow:fn=refund"]);
    create(nats, "run-timer", &["workflow:fn=timerwf"]);
    create(
        nats,
        "run-timer/0",
        &["workflow:timer=true", "workflow:parent=run-timer"],
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cli_journal_table_and_json() -> anyhow::Result<()> {
    let server = start_server().await?;
    let nats = &server.nats_url;
    seed(nats).await;

    let out = cli(nats, &["promises", "journal", "run-1", "--origin", "j"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout_text(&out);
    assert!(text.contains("SEQ"), "table header missing: {text}");
    for needle in [
        "run-1/0",
        "charge",
        "run-1/1",
        "sleep",
        "run-1/version/fraud",
        "run-1/inflight/0",
    ] {
        assert!(text.contains(needle), "missing {needle} in: {text}");
    }

    let out = cli(
        nats,
        &["promises", "journal", "run-1", "--origin", "j", "--json"],
    );
    assert!(out.status.success());
    let val = parse_stdout(&out);
    assert_eq!(val["root"]["id"], "run-1");
    assert_eq!(val["layout"], "slash");
    assert_eq!(val["entries"].as_array().unwrap().len(), 2);
    assert_eq!(val["entries"][0]["identity"], "charge");
    assert_eq!(val["entries"][1]["kind"], "sleep");
    assert_eq!(val["versions"][0]["changeId"], "fraud");
    assert_eq!(val["inflight"][0]["index"], 0);

    let out = cli(nats, &["promises", "journal", "missing", "--origin", "j"]);
    assert!(!out.status.success());

    let out = cli(
        nats,
        &[
            "promises",
            "inspect",
            "run-timer",
            "--origin",
            "j",
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_eq!(val["reason"]["kind"], "timer");
    assert_eq!(val["reason"]["timerId"], "run-timer/0");
    assert_eq!(val["root"]["id"], "run-timer");

    let out = cli(nats, &["promises", "inspect", "run-timer", "--origin", "j"]);
    assert!(out.status.success());
    let text = stdout_text(&out);
    assert!(text.contains("reason timer"), "unexpected output: {text}");
    assert!(text.contains("wait_for_timer"), "unexpected output: {text}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cli_runs_lists_roots_only() -> anyhow::Result<()> {
    let server = start_server().await?;
    let nats = &server.nats_url;
    seed(nats).await;

    let out = cli(
        nats,
        &[
            "promises", "runs", "--fn", "checkout", "--state", "pending", "--origin", "j", "--json",
        ],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    let ids: Vec<&str> = val["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["run-1", "run-2"]);

    let out = cli(
        nats,
        &["promises", "runs", "--fn", "checkout", "--origin", "j"],
    );
    assert!(out.status.success());
    let text = stdout_text(&out);
    assert!(
        text.contains("run-2") && !text.contains("run-3"),
        "unexpected table: {text}"
    );
    Ok(())
}
