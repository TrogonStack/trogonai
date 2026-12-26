//! Commands in a real guest, through the worker.

use std::net::{Ipv4Addr, TcpListener};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use serde_json::json;
use trogon_sandbox_contract::{
    CommandExitMarker, CommandOutput, CommandOutputChunk, ExecutionId, KillCommandResponse, LeaseError,
    PollCommandResponse, RunCommandResponse, StopCommandResponse, StopSignal,
};

use crate::constants::WAIT;
use crate::host_program::real;
use crate::support::{Fixture, Granted, TestResult, completed, wait_until_gone};

async fn start_detached(nats: &Fixture, lease: &Granted, script: &str) -> TestResult<ExecutionId> {
    let body = json!({"command": ["sh", "-c", script], "detached": true});
    match nats.verb(lease, "run_command", body).await? {
        RunCommandResponse::Started(started) => Ok(started.execution_id),
        other => Err(format!("not started: {other:?}").into()),
    }
}

async fn wait_for_end(nats: &Fixture, lease: &Granted, id: &ExecutionId) -> TestResult<CommandOutput> {
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
        match nats.verb(lease, "poll_command", json!({ "execution_id": id })).await? {
            PollCommandResponse::Running => tokio::time::sleep(Duration::from_millis(50)).await,
            PollCommandResponse::Completed(output) => return Ok(output),
            other => return Err(format!("not a result: {other:?}").into()),
        }
    }
    Err("the command does not end".into())
}

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn a_command_runs_as_the_lease_and_the_request_say() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(real()?).await?;
    let spec = json!({"working_dir": "/srv/a b", "env": {"FROM": "lease", "KEPT": "it's $HOME"}});
    let lease = nats.lease(&worker, "says", spec).await?;
    let print = "id -un; pwd; echo \"$FROM $KEPT\"; test -n \"$SANDBOX_EXECUTION_ID\" && echo named; cat | wc -c";
    let body = json!({"command": ["sh", "-c", print], "env": {"FROM": "call"}});
    let ran = completed(nats.verb(&lease, "run_command", body).await?)?;
    assert_eq!(ran, (0, "user\n/srv/a b\ncall it's $HOME\nnamed\n0\n".into()));
    // The folder was made for the lease's account.
    let touched = nats.run(&lease, &["touch", "mine"]).await?;
    assert_eq!(completed(touched)?.0, 0);
    let body = json!({"command": ["sh", "-c", "id -un; pwd"], "run_as_user": "root"});
    let ran = completed(nats.verb(&lease, "run_command", body).await?)?;
    assert_eq!(ran, (0, "root\n/root\n".into()));

    let body = json!({"command": ["sh", "-c", "echo before; sleep 30"], "timeout_seconds": 1});
    match nats.verb(&lease, "run_command", body).await? {
        RunCommandResponse::Completed(output) => {
            assert!(
                output.timed_out.is_timed_out() && output.stdout == b"before\n",
                "{output:?}"
            );
            assert_eq!(output.exit_code, CommandOutput::TIMED_OUT_EXIT_CODE);
        }
        other => return Err(format!("not completed: {other:?}").into()),
    }

    let body =
        json!({"command": ["sh", "-c", "echo head; head -c 300000 /dev/zero; echo tail"], "max_output_bytes": 100});
    match nats.verb(&lease, "run_command", body).await? {
        RunCommandResponse::Completed(output) => {
            assert!(
                output.stdout.starts_with(b"head") && output.stdout.ends_with(b"tail\n"),
                "{output:?}"
            );
            assert!(output.truncated.is_truncated());
        }
        other => return Err(format!("not completed: {other:?}").into()),
    }

    for detached in [false, true] {
        let body = json!({"command": ["echo", "x".repeat(64 << 10)], "detached": detached});
        let long: RunCommandResponse = nats.verb(&lease, "run_command", body).await?;
        assert!(
            matches!(&long, RunCommandResponse::Denied(LeaseError::InvalidSpec { reason }) if reason.contains("64512 bytes")),
            "{long:?}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn a_run_returns_when_its_program_ends() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(real()?).await?;
    let lease = nats.lease(&worker, "returns", json!({})).await?;
    let began = Instant::now();
    let ran = completed(nats.run(&lease, &["sh", "-c", "sleep 1234 & echo done"]).await?)?;
    assert_eq!(ran, (0, "done\n".into()));
    assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
    let left = nats
        .run(&lease, &["sh", "-c", "ps -o args | grep -c '[s]leep 1234'"])
        .await?;
    assert_eq!(completed(left)?.1, "1\n");
    Ok(())
}

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn a_detached_command_gets_the_signal_it_is_sent() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(real()?).await?;
    let lease = nats.lease(&worker, "signals", json!({})).await?;
    let polite = "trap 'echo bye; exit 5' TERM; echo up; while :; do sleep 0.1; done";
    let deaf = "trap '' TERM; while :; do sleep 0.1; done";

    let id = start_detached(&nats, &lease, polite).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let killed: KillCommandResponse = nats.verb(&lease, "kill_command", json!({ "execution_id": id })).await?;
    assert_eq!(killed, KillCommandResponse::Signaled);
    let output = wait_for_end(&nats, &lease, &id).await?;
    assert_eq!(
        (output.exit_code, output.stdout.as_slice()),
        (5, b"up\nbye\n".as_slice())
    );

    let id = start_detached(&nats, &lease, "sleep 1234").await?;
    let hup = json!({"execution_id": id, "signal": "hup"});
    let killed: KillCommandResponse = nats.verb(&lease, "kill_command", hup).await?;
    assert_eq!(killed, KillCommandResponse::Signaled);
    assert_eq!(wait_for_end(&nats, &lease, &id).await?.exit_code, 129);

    for (script, signal) in [(polite, StopSignal::Term), (deaf, StopSignal::Kill)] {
        let id = start_detached(&nats, &lease, script).await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let stop = json!({"execution_id": id, "grace_seconds": 2});
        let stopped: StopCommandResponse = nats.verb(&lease, "stop_command", stop).await?;
        assert_eq!(stopped, StopCommandResponse::Stopped { signal });
    }
    let left = nats
        .run(&lease, &["sh", "-c", "ps -o args | grep -c '[s]leep 0.1'"])
        .await?;
    assert_eq!(completed(left)?.1, "0\n");
    Ok(())
}

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn streamed_output_comes_in_order_and_redacted_and_ends_with_the_exit() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(real()?).await?;
    let lease = nats.lease(&worker, "streams", json!({})).await?;
    let jetstream = async_nats::jetstream::new(nats.client.clone());
    jetstream
        .create_stream(async_nats::jetstream::stream::Config {
            name: "EVIDENCE".into(),
            subjects: vec!["sandbox.evidence.>".into()],
            ..Default::default()
        })
        .await?;
    let mut evidence = nats.client.subscribe("sandbox.evidence.streams.>").await?;
    nats.client.flush().await?;
    let script = "echo one; sleep 0.3; echo hunter2-secret; sleep 0.3; echo three >&2; exit 4";
    let body = json!({
        "command": ["sh", "-c", script],
        "stream_output": true,
        "detached": true,
        "redact_values": ["hunter2-secret"],
    });
    let started: RunCommandResponse = nats.verb(&lease, "run_command", body).await?;
    assert!(matches!(started, RunCommandResponse::Started(_)), "{started:?}");
    let (mut shown, mut next) = (Vec::new(), 0);
    let marker = loop {
        let message = tokio::time::timeout(WAIT, evidence.next())
            .await?
            .ok_or("no evidence")?;
        if message.subject.contains("command_exit") {
            break serde_json::from_slice::<CommandExitMarker>(&message.payload)?;
        }
        let chunk: CommandOutputChunk = serde_json::from_slice(&message.payload)?;
        if chunk.stream == trogon_sandbox_contract::OutputStream::Stdout {
            assert_eq!(chunk.seq, next);
            next += 1;
        }
        shown.extend(chunk.data);
    };
    assert_eq!(String::from_utf8(shown)?, "one\n[REDACTED]\nthree\n");
    assert_eq!(marker.exit_code, Some(4));
    Ok(())
}

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn a_lease_reaches_no_network_and_sees_nothing_of_the_worker() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(real()?).await?;
    let lease = nats
        .lease(&worker, "alone", json!({"network_policy": "deny_all"}))
        .await?;
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let script = format!(
        "for host in 127.0.0.1 10.0.2.2 host.docker.internal; do echo hi | nc -w 2 $host {port}; done; \
         echo hi | nc -w 3 1.1.1.1 443 | wc -c; nslookup example.com 2>/dev/null | grep -c '^Name:'"
    );
    assert_eq!(completed(nats.run(&lease, &["sh", "-c", &script]).await?)?.1, "0\n0\n");
    assert!(listener.accept().is_err(), "the guest reached this machine");
    let seen = completed(
        nats.run(&lease, &["sh", "-c", "env; cat /proc/*/environ | tr '\\0' '\\n'"])
            .await?,
    )?
    .1;
    assert!(!seen.contains("worker-secret"), "{seen}");
    Ok(())
}

#[tokio::test]
#[ignore = "needs a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn a_guest_that_powers_off_or_loses_its_worker_leaves_nothing() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(real()?).await?;
    let lease = nats.lease(&worker, "off", json!({})).await?;
    let body = json!({"command": ["poweroff", "-f"], "run_as_user": "root"});
    let ended: RunCommandResponse = nats.verb(&lease, "run_command", body).await?;
    assert!(matches!(ended, RunCommandResponse::Denied(_)), "{ended:?}");
    nats.wait_for_held(0).await?;
    assert!(nats.lease_folders()?.is_empty() && worker.hosts().await?.is_empty());

    let lease = nats.lease(&worker, "crash", json!({})).await?;
    start_detached(&nats, &lease, "cat /dev/zero").await?;
    let hosts = worker.hosts().await?;
    assert_eq!(hosts.len(), 1);
    worker.crash().await?;
    wait_until_gone(&hosts, Duration::from_secs(5)).await
}

#[tokio::test]
#[ignore = "needs public network access, a wasmkernel kernel set and the built host: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
async fn a_package_the_operator_prepared_is_there_and_the_network_is_not() -> TestResult {
    let nats = Fixture::start().await?;
    let mut options = real()?;
    options.extend(["--prepare".into(), "apk add --no-cache python3".into()]);
    options.extend(["--prepare-allow-hosts".into(), "dl-cdn.alpinelinux.org".into()]);
    let worker = nats.worker(options).await?;
    let lease = nats.lease(&worker, "python", json!({})).await?;
    let script = "python3 -c 'print(6 * 7)'; nslookup dl-cdn.alpinelinux.org | grep -c '^Name:'";
    assert_eq!(completed(nats.run(&lease, &["sh", "-c", script]).await?)?.1, "42\n0\n");
    Ok(())
}
