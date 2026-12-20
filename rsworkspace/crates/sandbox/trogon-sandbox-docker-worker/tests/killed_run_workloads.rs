//! A test run killed with SIGKILL leaves no workload container of its worker running (#3107).
//!
//! Nothing in a killed tree can remove the containers its worker made, so they have to be tied to the test process
//! lifeline instead: the worker puts them in the PID namespace of the lifeline container, and the kernel ends them
//! with it.

#![allow(clippy::disallowed_methods, reason = "tests drive the daemon directly")]
#![cfg(unix)]

mod image_support;
mod targeted_process_support;

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, ensure};
use bollard::errors::Error;
use bollard::models::ContainerInspectResponse;
use targeted_process_support::{Native, Nats, bounded, first_heartbeat, fresh_id};
use trogon_sandbox_contract::{LeaseId, ProviderDispatchReply, ProviderKind, WorkerHeartbeat};
use trogon_sandbox_protocol::{OP_LEASE_DISPATCH, subjects};
use trogon_sandbox_providers::{in_unknown_state, is_missing_container};

const CHILD: &str = "KILLED_RUN_WORKLOADS_CHILD";
/// The [`CHILD`] value that makes the child fail at once with [`CHILD_FAILURE`].
const FAILING_CHILD: &str = "fail";
const CHILD_FAILURE: &str = "the child was told to fail";
const WORKLOAD_PREFIX: &str = "killed-run-workload=";
const LIFELINE_PREFIX: &str = "killed-run-lifeline=";
/// How long a workload may keep running after its run was killed: the kernel ends it with the lifeline at once, and
/// the engine only has to notice.
const WORKLOAD_GONE_LIMIT: Duration = Duration::from_secs(10);
/// How long to wait for the rest of a killed child's output.
const CHILD_OUTPUT_LIMIT: Duration = Duration::from_secs(5);

/// Whether an inspect of `container` leaves open that it still runs. Podman has two states bollard rejects:
/// `stopping`, where only a later inspect can tell, and `stopped`, where the process has ended and only the cleanup
/// is left, which takes a loaded engine longer than [`WORKLOAD_GONE_LIMIT`].
fn may_run(inspected: Result<ContainerInspectResponse, Error>, container: &str) -> anyhow::Result<bool> {
    match inspected {
        Ok(inspected) => Ok(inspected.state.and_then(|state| state.running).unwrap_or(false)),
        Err(error) if is_missing_container(&error, container) => Ok(false),
        Err(Error::JsonDataError { message, .. }) if message.starts_with("unknown variant `stopped`") => Ok(false),
        Err(error) if in_unknown_state(&error) => Ok(true),
        Err(error) => Err(error.into()),
    }
}

#[test]
fn a_workload_may_run_while_podman_stops_it_but_not_once_stopped() -> anyhow::Result<()> {
    for (state, expected) in [("stopping", true), ("stopped", false)] {
        let reply = format!(r#"{{"State":{{"Status":"{state}","Running":false}}}}"#);
        let rejected = serde_json::from_str::<ContainerInspectResponse>(&reply).map_err(|error| Error::JsonDataError {
            message: error.to_string(),
            column: error.column(),
        });
        ensure!(rejected.is_err(), "bollard now knows the state {state}");
        ensure!(may_run(rejected, "4f0c")? == expected, "{state}");
    }
    Ok(())
}

fn child_mode() -> Option<std::ffi::OsString> {
    trogon_std::env::ReadEnv::var_os(&trogon_std::env::SystemEnv, CHILD)
}

/// Runs in its own process, which the test below kills: starts a worker, has it create a workload, reports the
/// ids, then waits to be killed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killed_child() -> anyhow::Result<()> {
    let Some(mode) = child_mode() else {
        return Ok(());
    };
    ensure!(mode != FAILING_CHILD, CHILD_FAILURE);
    let nats = Nats::start().await?;
    let directory = tempfile::tempdir()?;
    let signer = targeted_process_support::signer()?;
    let owner = format!("killed-run-{}", fresh_id());
    // Pulls the workload image before the worker's first lease needs it.
    let _native = Native::new(owner.clone()).await?;
    let mut heartbeats = nats
        .client
        .subscribe(subjects::worker_heartbeat_filter(ProviderKind::LocalDocker))
        .await?;
    trogon_nats::test_support::confirm_subscribed(&nats.client).await?;
    let _worker = targeted_process_support::worker(&nats, &directory.path().join("state"), &owner, &signer)?;
    let message = first_heartbeat(&mut heartbeats, "the Docker worker").await?;
    serde_json::from_slice::<WorkerHeartbeat>(&message.payload)?;
    let subject = subjects::provider_dispatch(ProviderKind::LocalDocker);
    bounded(
        "the worker's legacy intake subscription",
        Duration::from_secs(10),
        async {
            while nats.subscriptions(&subject).await?.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, anyhow::Error>(())
        },
    )
    .await?;
    let lease = LeaseId::new("killed-run-legacy");
    let payload = targeted_process_support::dispatch_payload(
        "killed-run",
        &lease,
        targeted_process_support::registry_image(),
        None,
        None,
    )?;
    let body = signer
        .sign_payload(&serde_json::to_vec(&payload)?, OP_LEASE_DISPATCH)
        .map_err(anyhow::Error::msg)?;
    let reply = nats
        .request(
            "dispatch the lease",
            subject,
            None,
            body,
            targeted_process_support::DISPATCH_REPLY_LIMIT,
        )
        .await?;
    let grant = match serde_json::from_slice(&reply.payload)? {
        ProviderDispatchReply::Granted(grant) => grant,
        refused => anyhow::bail!("the worker did not grant the lease: {refused:?}"),
    };
    eprintln!("{LIFELINE_PREFIX}{}", nats.lifeline);
    eprintln!("{WORKLOAD_PREFIX}{}", grant.sandbox_id);
    tokio::time::sleep(Duration::from_secs(300)).await;
    Ok(())
}

/// Runs [`killed_child`] in `mode`, kills it once it has a workload, and returns the workload and lifeline ids. An
/// error carries what the child wrote to stderr.
async fn killed_run(mode: &str) -> anyhow::Result<(String, String)> {
    // Its own process group, so one signal ends the child and the worker it started, as a runner timeout kills
    // the whole nextest tree.
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--exact", "killed_child", "--nocapture"])
        .env(CHILD, mode)
        // Only the test harness writes there, and its "FAILED" for the child would read as a failure of this run.
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let group = child.id().to_string();
    let stderr = child.stderr.take().context("the child's stderr")?;
    let (ids, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = ids.send(line);
        }
    });
    let mut output = Vec::new();
    let (mut workload, mut lifeline) = (None, None);
    let started = bounded("the child creating a workload", Duration::from_secs(300), async {
        while workload.is_none() || lifeline.is_none() {
            while let Ok(line) = received.try_recv() {
                if let Some(id) = line.strip_prefix(WORKLOAD_PREFIX) {
                    workload = Some(id.to_owned());
                } else if let Some(id) = line.strip_prefix(LIFELINE_PREFIX) {
                    lifeline = Some(id.to_owned());
                }
                output.push(line);
            }
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("the child ended before it had a workload: {status}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    let kill = Command::new("kill")
        .args(["-KILL", "--", &format!("-{group}")])
        .status()?;
    let _ = child.wait();
    if let Err(error) = started {
        while let Ok(line) = received.recv_timeout(CHILD_OUTPUT_LIMIT) {
            output.push(line);
        }
        anyhow::bail!("{error:#}\nthe child's stderr:\n{}", output.join("\n"));
    }
    ensure!(kill.success(), "kill the child's process group");
    Ok((
        workload.context("the workload id")?,
        lifeline.context("the lifeline id")?,
    ))
}

#[tokio::test]
async fn a_child_that_fails_before_it_has_a_workload_reports_its_own_error() -> anyhow::Result<()> {
    let Err(error) = killed_run(FAILING_CHILD).await else {
        anyhow::bail!("a child that fails has no workload");
    };
    ensure!(error.to_string().contains(CHILD_FAILURE), "{error:?}");
    Ok(())
}

#[tokio::test]
async fn a_run_killed_with_sigkill_leaves_no_workload_running() -> anyhow::Result<()> {
    let (workload, lifeline) = killed_run("1").await?;
    let docker = bollard::Docker::connect_with_defaults()?;

    let gone = bounded("the workload stopping after SIGKILL", WORKLOAD_GONE_LIMIT, async {
        loop {
            if !may_run(docker.inspect_container(&workload, None).await, &workload)? {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    // Reported, not asserted: rootless Podman keeps an exited auto-remove container whose removal raced the removal
    // of the containers that joined its PID namespace (see `test_support/lifeline.rs`).
    let mut lifeline_state = String::new();
    for _ in 0..30 {
        lifeline_state = match docker.inspect_container(&lifeline, None).await {
            Ok(inspected) => format!("{:?}", inspected.state.and_then(|state| state.status)),
            Err(error) if is_missing_container(&error, &lifeline) => "removed".to_owned(),
            Err(error) => format!("inspect failed: {error}"),
        };
        if lifeline_state == "removed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    eprintln!("lifeline container 15 s after the kill: {lifeline_state}");
    // Only the two containers this run made, whatever the assertion says.
    for id in [&workload, &lifeline] {
        let _ = trogon_nats::test_support::kill_then_remove(&docker, id).await;
    }
    gone
}
