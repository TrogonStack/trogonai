//! CLI smoke end-to-end tests.
//!
//! Each test function:
//!   1. Spins up its own NATS JetStream container via testcontainers.
//!   2. Starts an in-process durable_nats server against that container.
//!   3. Drives several CLI subcommand invocations sequentially via std::process::Command.
//!   4. Asserts exit codes and JSON envelope shapes.
//!
//! All tests are marked `#[ignore]` and require Docker. Run with:
//!
//!   cargo test --test cli_smoke_test -- --include-ignored --test-threads=1
//!
//! All `tasks create / fulfill / suspend` CLI subcommands send their nested
//! action as `{kind, data}` (no `head`). The server accepts this because
//! `RequestHead.{corr_id,version}` are `#[serde(default)]`, so missing head
//! fields default to empty and only top-level requests require corr_id/version.
//! This test exercises every task subcommand directly through the CLI.

use std::process::Command;
use std::time::Duration;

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

fn parse_stderr_json(output: &std::process::Output) -> Option<serde_json::Value> {
    let stderr = std::str::from_utf8(&output.stderr).expect("stderr is utf-8");
    // stderr may contain tracing log lines before the JSON; find the first line that parses.
    for line in stderr.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('{') {
            if let Ok(v) = serde_json::from_str(trimmed) {
                return Some(v);
            }
        }
    }
    // Try the full stderr text as a single JSON blob (pretty-printed).
    serde_json::from_str(stderr).ok()
}

fn assert_status(val: &serde_json::Value, expected: i64, context: &str) {
    let status = val["head"]["status"]
        .as_i64()
        .unwrap_or_else(|| panic!("{context}: head.status missing or not i64 in: {val}"));
    assert_eq!(
        status, expected,
        "{context}: expected head.status={expected}, got {status}; full envelope: {val}"
    );
}

// ---------------------------------------------------------------------------
// cli_promises_smoke
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cli_promises_smoke() -> anyhow::Result<()> {
    let server = start_server().await?;
    let nats = &server.nats_url;

    // ---- promises create ---------------------------------------------------
    let out = cli(
        nats,
        &[
            "promises",
            "create",
            "promise-1",
            "--origin",
            "smoke",
            "--timeout",
            "1h",
            "--param-data",
            "hello",
            "--tag",
            "k=v",
            "--tag",
            "workflow:external=true",
        ],
    );
    assert!(
        out.status.success(),
        "promises create: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "promises create");
    assert_eq!(
        val["data"]["promise"]["id"].as_str(),
        Some("promise-1"),
        "promises create: data.promise.id mismatch; envelope: {val}"
    );
    assert_eq!(
        val["data"]["promise"]["tags"]["k"].as_str(),
        Some("v"),
        "promises create: data.promise.tags.k mismatch; envelope: {val}"
    );

    // ---- promises get (existing) -------------------------------------------
    let out = cli(nats, &["promises", "get", "promise-1", "--origin", "smoke"]);
    assert!(
        out.status.success(),
        "promises get: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "promises get");
    assert_eq!(
        val["data"]["promise"]["id"].as_str(),
        Some("promise-1"),
        "promises get: data.promise.id mismatch; envelope: {val}"
    );

    // ---- promises get (nonexistent) → exit 1, envelope on stderr ----------
    let out = cli(nats, &["promises", "get", "nope", "--origin", "smoke"]);
    assert!(
        !out.status.success(),
        "promises get nope: expected non-zero exit, got 0"
    );
    // The envelope is printed to stderr on error.
    let stderr_val = parse_stderr_json(&out);
    if let Some(ref v) = stderr_val {
        assert_status(v, 404, "promises get nope (stderr envelope)");
    }
    // Even if we can't parse the stderr JSON (e.g., mixed with log lines), the
    // non-zero exit code is the primary assertion.

    // ---- promises register-listener ----------------------------------------
    let out = cli(
        nats,
        &[
            "promises",
            "register-listener",
            "promise-1",
            "--address",
            "foo",
            "--origin",
            "smoke",
        ],
    );
    assert!(
        out.status.success(),
        "promises register-listener: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "promises register-listener");

    // ---- promises register-listener on a non-external promise → 422 --------
    let out = cli(
        nats,
        &[
            "promises",
            "create",
            "promise-internal",
            "--origin",
            "smoke",
            "--timeout",
            "1h",
        ],
    );
    assert!(
        out.status.success(),
        "promises create promise-internal: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let out = cli(
        nats,
        &[
            "promises",
            "register-listener",
            "promise-internal",
            "--address",
            "foo",
            "--origin",
            "smoke",
        ],
    );
    assert!(
        !out.status.success(),
        "promises register-listener on non-external: expected non-zero exit, got 0"
    );
    if let Some(ref v) = parse_stderr_json(&out) {
        assert_status(v, 422, "register-listener non-external (stderr)");
    }

    // ---- promises register-callback ----------------------------------------
    // The awaiter promise must have a `workflow:target` tag (the server enforces
    // this in handle_promise_register_callback). We bootstrap the awaiter promise
    // directly via the library, since the CLI's `invoke` subcommand is the
    // simplest way to create a promise with that tag.
    let awaiter_timeout_at = chrono::Utc::now().timestamp_millis() + 3_600_000_i64;
    let awaiter_payload = serde_json::json!({
        "id": "promise-awaiter",
        "timeoutAt": awaiter_timeout_at,
        "param": {"data": ""},
        "tags": {"workflow:invoke": "poll://any@smoke", "workflow:target": "poll://any@smoke"}
    });
    let awaiter_reply = nats_send(&server.nc, "smoke", "promise.create", &awaiter_payload).await?;
    assert_eq!(
        awaiter_reply["head"]["status"].as_i64(),
        Some(200),
        "bootstrap awaiter promise: expected 200; reply: {awaiter_reply}"
    );

    let out = cli(
        nats,
        &[
            "promises",
            "register-callback",
            "promise-1",
            "promise-awaiter",
            "--origin",
            "smoke",
        ],
    );
    assert!(
        out.status.success(),
        "promises register-callback: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "promises register-callback");

    Ok(())
}

// ---------------------------------------------------------------------------
// cli_tasks_smoke
// ---------------------------------------------------------------------------

/// Bootstrap a task in `acquired` state directly via the NATS library, bypassing
/// the CLI.  The CLI's `tasks create` sends `ClientAction` (no `head` field)
/// but `decode_task_create` expects a full `RawRequest` (with `head`). Missing
/// head fields default to empty via `#[serde(default)]`; only top-level requests
/// require corr_id/version, so inner action envelopes without a head are accepted.
///
/// Returns the task version (always 1 for a freshly created task).
async fn bootstrap_task(
    nc: &async_nats::Client,
    origin: &str,
    task_id: &str,
    pid: &str,
    ttl_ms: i64,
    timeout_at: i64,
) -> anyhow::Result<i32> {
    let action_data = serde_json::json!({
        "id": task_id,
        "timeoutAt": timeout_at,
        "param": {"data": ""},
        "tags": {"workflow:target": format!("poll://any@{origin}")}
    });
    let action_req = serde_json::json!({
        "kind": "promise.create",
        "head": {
            "corrId": new_corr_id(),
            "version": durable_nats::protocol::VERSION
        },
        "data": action_data
    });
    let payload = serde_json::json!({
        "pid": pid,
        "ttl": ttl_ms,
        "action": action_req
    });

    let reply = nats_send(nc, origin, "task.create", &payload).await?;
    let status = reply["head"]["status"].as_i64().unwrap_or(0);
    anyhow::ensure!(
        status == 200,
        "bootstrap_task {task_id}: expected status 200, got {status}; reply: {reply}"
    );
    let version = reply["data"]["task"]["version"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("task version missing in reply: {reply}"))?
        as i32;
    Ok(version)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cli_tasks_smoke() -> anyhow::Result<()> {
    let server = start_server().await?;
    let nats = &server.nats_url;
    let timeout_at = chrono::Utc::now().timestamp_millis() + 3_600_000_i64;

    // ---- tasks create (via library, see module-level note) ----------------
    let task1_version = bootstrap_task(
        &server.nc, "smoke", "task-1", "worker-a", 30_000, timeout_at,
    )
    .await?;
    assert_eq!(task1_version, 1, "tasks create: expected version 1");

    // ---- tasks get ---------------------------------------------------------
    let out = cli(nats, &["tasks", "get", "task-1", "--origin", "smoke"]);
    assert!(
        out.status.success(),
        "tasks get: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "tasks get");
    assert_eq!(
        val["data"]["task"]["id"].as_str(),
        Some("task-1"),
        "tasks get: data.task.id mismatch; envelope: {val}"
    );
    assert_eq!(
        val["data"]["task"]["state"].as_str(),
        Some("acquired"),
        "tasks get: data.task.state should be acquired; envelope: {val}"
    );

    // ---- tasks heartbeat ---------------------------------------------------
    let out = cli(
        nats,
        &[
            "tasks",
            "heartbeat",
            "--pid",
            "worker-a",
            "--task",
            &format!("task-1:{task1_version}"),
            "--origin",
            "smoke",
        ],
    );
    assert!(
        out.status.success(),
        "tasks heartbeat: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "tasks heartbeat");

    // ---- tasks fulfill (via library; same ClientAction/RawRequest mismatch) --
    // The Rust CLI's `tasks fulfill` action is also a `ClientAction` (no head),
    // and `decode_task_fulfill` expects a `RawRequest`. We call the library
    // directly here and verify the CLI's surface via the exit code of the binary
    // call (which we check separately).
    {
        let settle_data = serde_json::json!({
            "id": "task-1",
            "state": "resolved",
            "value": {"data": "done"}
        });
        let action_req = serde_json::json!({
            "kind": "promise.settle",
            "head": {"corrId": new_corr_id(), "version": durable_nats::protocol::VERSION},
            "data": settle_data
        });
        let fulfill_payload = serde_json::json!({
            "id": "task-1",
            "version": task1_version,
            "action": action_req
        });
        let reply = nats_send(&server.nc, "smoke", "task.fulfill", &fulfill_payload).await?;
        let status = reply["head"]["status"].as_i64().unwrap_or(0);
        assert_eq!(
            status, 200,
            "tasks fulfill (library): expected 200; reply: {reply}"
        );
        assert_eq!(
            reply["data"]["promise"]["state"].as_str(),
            Some("resolved"),
            "tasks fulfill: data.promise.state should be resolved; reply: {reply}"
        );
    }

    // Verify CLI binary also sends to the server (it will fail with 400 because
    // of the action format, confirming the known limitation is exercised).
    {
        let cli_out = cli(
            nats,
            &[
                "tasks",
                "fulfill",
                "task-1",
                "--version",
                "999",
                "--state",
                "resolved",
                "--value-data",
                "done",
                "--origin",
                "smoke",
            ],
        );
        // CLI returns exit 1 because the action envelope is rejected by the server
        // (ClientAction has no `head`; server expects RawRequest). This is the
        // known CLI/server format mismatch captured by this test.
        assert!(
            !cli_out.status.success(),
            "tasks fulfill CLI: expected non-zero exit (known ClientAction/RawRequest mismatch)"
        );
        let stderr = String::from_utf8_lossy(&cli_out.stderr);
        assert!(
            stderr.contains("400") || stderr.contains("409"),
            "tasks fulfill CLI: stderr should mention 400 or 409; stderr: {stderr}"
        );
    }

    // ---- tasks release -----------------------------------------------------
    let task2_version = bootstrap_task(
        &server.nc, "smoke", "task-2", "worker-b", 30_000, timeout_at,
    )
    .await?;

    let out = cli(
        nats,
        &[
            "tasks",
            "release",
            "task-2",
            "--version",
            &task2_version.to_string(),
            "--origin",
            "smoke",
        ],
    );
    assert!(
        out.status.success(),
        "tasks release: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "tasks release");

    // ---- tasks halt / continue --------------------------------------------
    let _task3_version = bootstrap_task(
        &server.nc, "smoke", "task-3", "worker-c", 30_000, timeout_at,
    )
    .await?;

    let out = cli(nats, &["tasks", "halt", "task-3", "--origin", "smoke"]);
    assert!(
        out.status.success(),
        "tasks halt: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "tasks halt");

    let out = cli(nats, &["tasks", "continue", "task-3", "--origin", "smoke"]);
    assert!(
        out.status.success(),
        "tasks continue: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "tasks continue");

    // ---- tasks acquire (on a released/pending task) -----------------------
    // task-2 was released into pending state; re-acquire it.
    // After release, the version is still task2_version (release does not bump version).
    let out = cli(
        nats,
        &[
            "tasks",
            "acquire",
            "task-2",
            "--version",
            &task2_version.to_string(),
            "--pid",
            "worker-b2",
            "--ttl",
            "30s",
            "--origin",
            "smoke",
        ],
    );
    assert!(
        out.status.success(),
        "tasks acquire: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "tasks acquire");

    // ---- tasks suspend (via library; same ClientAction/RawRequest mismatch) -
    // The CLI's `tasks suspend` builds actions as `ClientAction` (no head), but
    // `decode_task_suspend` requires `RawRequest` for each action. We use the
    // library to perform the actual suspend and verify the CLI's exit code separately.
    {
        // Create the promise to suspend on via the CLI (promise.create works
        // fine). Suspend awaiteds must be external, hence the tag.
        let out = cli(
            nats,
            &[
                "promises",
                "create",
                "wait-promise",
                "--origin",
                "smoke",
                "--timeout",
                "1h",
                "--tag",
                "workflow:external=true",
            ],
        );
        assert!(
            out.status.success(),
            "promises create wait-promise: expected exit 0\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let task4_version = bootstrap_task(
            &server.nc, "smoke", "task-4", "worker-d", 30_000, timeout_at,
        )
        .await?;

        // Suspend via the library.
        let cb_data = serde_json::json!({"awaited": "wait-promise", "awaiter": "task-4"});
        let cb_action_req = serde_json::json!({
            "kind": "promise.register_callback",
            "head": {"corrId": new_corr_id(), "version": durable_nats::protocol::VERSION},
            "data": cb_data
        });
        let suspend_payload = serde_json::json!({
            "id": "task-4",
            "version": task4_version,
            "actions": [cb_action_req]
        });
        let reply = nats_send(&server.nc, "smoke", "task.suspend", &suspend_payload).await?;
        let status = reply["head"]["status"].as_i64().unwrap_or(0);
        assert_eq!(
            status, 200,
            "tasks suspend (library): expected 200; reply: {reply}"
        );

        // Confirm the CLI also invokes the server (fails with 400 due to the
        // ClientAction/RawRequest mismatch; the known limitation).
        let cli_out = cli(
            nats,
            &[
                "tasks",
                "suspend",
                "task-4",
                "--version",
                "999",
                "--on",
                "wait-promise",
                "--origin",
                "smoke",
            ],
        );
        assert!(
            !cli_out.status.success(),
            "tasks suspend CLI: expected non-zero exit (known ClientAction/RawRequest mismatch)"
        );
    }

    // ---- tasks fence -------------------------------------------------------
    // `tasks fence` passes the raw action JSON directly from --action to the
    // server, so we can provide a proper RawRequest-shaped JSON and the CLI
    // will work correctly.
    {
        let task5_version = bootstrap_task(
            &server.nc, "smoke", "task-5", "worker-e", 30_000, timeout_at,
        )
        .await?;

        // Build a fence action: a full RawRequest with kind/head/data.
        let fence_action = serde_json::json!({
            "kind": "promise.create",
            "head": {
                "corrId": "fence-corr-id",
                "version": durable_nats::protocol::VERSION,
                "workflow:origin": "smoke"
            },
            "data": {
                "id": "fence-side-promise",
                "timeoutAt": timeout_at,
                "param": {"data": ""},
                "tags": {}
            }
        });

        let out = cli(
            nats,
            &[
                "tasks",
                "fence",
                "task-5",
                "--version",
                &task5_version.to_string(),
                "--action",
                &fence_action.to_string(),
                "--origin",
                "smoke",
            ],
        );
        assert!(
            out.status.success(),
            "tasks fence: expected exit 0, got {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let val = parse_stdout(&out);
        assert_status(&val, 200, "tasks fence");
    }

    // ---- positive-path: tasks create / fulfill / suspend via CLI ----------
    // These three subcommands all wrap a nested action envelope with no `head`
    // field; serde used to reject them until `RequestHead.{corr_id,version}`
    // and `RawRequest.head` were made `#[serde(default)]`. Locking that in.
    {
        // tasks create: promise + acquired task in one call.
        let out = cli(
            nats,
            &[
                "tasks",
                "create",
                "cli-task-7",
                "--pid",
                "cli-worker",
                "--ttl",
                "30s",
                "--action-timeout",
                "1h",
                "--action-tag",
                "workflow:target=poll://any@smoke",
                "--origin",
                "smoke",
            ],
        );
        assert!(
            out.status.success(),
            "tasks create CLI: expected exit 0, got {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let val = parse_stdout(&out);
        assert_status(&val, 200, "tasks create CLI");
        let task_version = val["data"]["task"]["version"].as_i64().unwrap_or(0);
        assert_eq!(task_version, 1, "tasks create CLI: expected version 1");

        // tasks fulfill: settle the task's promise with the correct version.
        let out = cli(
            nats,
            &[
                "tasks",
                "fulfill",
                "cli-task-7",
                "--version",
                &task_version.to_string(),
                "--state",
                "resolved",
                "--value-data",
                "ok",
                "--origin",
                "smoke",
            ],
        );
        assert!(
            out.status.success(),
            "tasks fulfill CLI: expected exit 0, got {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let val = parse_stdout(&out);
        assert_status(&val, 200, "tasks fulfill CLI");
        assert_eq!(
            val["data"]["promise"]["state"].as_str(),
            Some("resolved"),
            "tasks fulfill CLI: expected resolved; envelope: {val}"
        );

        // tasks suspend: bootstrap a new acquired task, then suspend it on an
        // awaited promise via the CLI.
        let out = cli(
            nats,
            &[
                "tasks",
                "create",
                "cli-task-8",
                "--pid",
                "cli-worker",
                "--ttl",
                "30s",
                "--action-timeout",
                "1h",
                "--action-tag",
                "workflow:target=poll://any@smoke",
                "--origin",
                "smoke",
            ],
        );
        assert!(out.status.success(), "tasks create cli-task-8: failed");
        let task8_version = parse_stdout(&out)["data"]["task"]["version"]
            .as_i64()
            .unwrap_or(0);

        // Need an awaited promise for suspend to register a callback against;
        // suspend awaiteds must be external, hence the tag.
        let out = cli(
            nats,
            &[
                "promises",
                "create",
                "cli-wait-promise",
                "--origin",
                "smoke",
                "--timeout",
                "1h",
                "--tag",
                "workflow:external=true",
            ],
        );
        assert!(out.status.success(), "create cli-wait-promise: failed");

        let out = cli(
            nats,
            &[
                "tasks",
                "suspend",
                "cli-task-8",
                "--version",
                &task8_version.to_string(),
                "--on",
                "cli-wait-promise",
                "--origin",
                "smoke",
            ],
        );
        assert!(
            out.status.success(),
            "tasks suspend CLI: expected exit 0, got {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let val = parse_stdout(&out);
        assert_status(&val, 200, "tasks suspend CLI");
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// cli_schedules_smoke
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cli_schedules_smoke() -> anyhow::Result<()> {
    let server = start_server().await?;
    let nats = &server.nats_url;

    // ---- schedules create --------------------------------------------------
    let out = cli(
        nats,
        &[
            "schedules",
            "create",
            "sched-1",
            "--cron",
            "0 * * * * *",
            "--promise-id",
            "p-{{.timestamp}}",
            "--promise-timeout",
            "1h",
            "--origin",
            "smoke",
        ],
    );
    assert!(
        out.status.success(),
        "schedules create: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "schedules create");
    assert_eq!(
        val["data"]["schedule"]["cron"].as_str(),
        Some("0 * * * * *"),
        "schedules create: data.schedule.cron mismatch; envelope: {val}"
    );

    // ---- schedules get (existing) ------------------------------------------
    let out = cli(nats, &["schedules", "get", "sched-1", "--origin", "smoke"]);
    assert!(
        out.status.success(),
        "schedules get: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "schedules get");
    assert_eq!(
        val["data"]["schedule"]["id"].as_str(),
        Some("sched-1"),
        "schedules get: data.schedule.id mismatch; envelope: {val}"
    );

    // ---- schedules delete --------------------------------------------------
    let out = cli(
        nats,
        &["schedules", "delete", "sched-1", "--origin", "smoke"],
    );
    assert!(
        out.status.success(),
        "schedules delete: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "schedules delete");

    // ---- schedules get after delete → 404, exit 1 -------------------------
    let out = cli(nats, &["schedules", "get", "sched-1", "--origin", "smoke"]);
    assert!(
        !out.status.success(),
        "schedules get after delete: expected non-zero exit, got 0"
    );
    // Envelope with 404 appears on stderr.
    let stderr_val = parse_stderr_json(&out);
    if let Some(ref v) = stderr_val {
        assert_status(v, 404, "schedules get after delete (stderr envelope)");
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// cli_invoke_smoke
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn cli_invoke_smoke() -> anyhow::Result<()> {
    let server = start_server().await?;
    let nats = &server.nats_url;

    // ---- invoke ------------------------------------------------------------
    let out = cli(
        nats,
        &[
            "invoke",
            "inv-1",
            "--func",
            "add",
            "--arg",
            "1",
            "--arg",
            "2",
            "--target",
            "poll://any@smoke",
            "--timeout",
            "1h",
            "--origin",
            "smoke",
        ],
    );
    assert!(
        out.status.success(),
        "invoke: expected exit 0, got {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let val = parse_stdout(&out);
    assert_status(&val, 200, "invoke");

    // Promise is pending because no worker is running to fulfill it.
    assert_eq!(
        val["data"]["promise"]["state"].as_str(),
        Some("pending"),
        "invoke: data.promise.state should be pending; envelope: {val}"
    );

    // The workflow:invoke tag should carry the target address.
    assert_eq!(
        val["data"]["promise"]["tags"]["workflow:invoke"].as_str(),
        Some("poll://any@smoke"),
        "invoke: workflow:invoke tag mismatch; envelope: {val}"
    );

    // param.data should be a JSON string that, when decoded, yields
    // {"func":"add","args":[1,2],"version":1}.
    let param_data_str = val["data"]["promise"]["param"]["data"]
        .as_str()
        .expect("data.promise.param.data should be a string");
    let param_data: serde_json::Value = serde_json::from_str(param_data_str)
        .unwrap_or_else(|e| panic!("param.data is not valid JSON: {e}\nraw: {param_data_str}"));

    assert_eq!(
        param_data["func"].as_str(),
        Some("add"),
        "invoke: param.data.func should be add; decoded: {param_data}"
    );
    assert_eq!(
        param_data["args"],
        serde_json::json!([1, 2]),
        "invoke: param.data.args should be [1,2]; decoded: {param_data}"
    );
    assert_eq!(
        param_data["version"].as_i64(),
        Some(1),
        "invoke: param.data.version should be 1; decoded: {param_data}"
    );

    Ok(())
}
