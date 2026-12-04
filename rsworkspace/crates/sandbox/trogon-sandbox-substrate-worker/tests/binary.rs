mod support;

use std::process::Stdio;
use std::time::Duration;

use futures::StreamExt;
use tokio::process::Command;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::ProviderKind;
use trogon_sandbox_protocol::subjects::worker_heartbeat_filter;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const WAIT: Duration = Duration::from_secs(60);

#[tokio::test]
async fn the_binary_serves_until_interrupted() -> TestResult {
    let nats = JetStreamTestServer::start().await;
    let (control, control_plane) = support::control_plane()?;

    let mut heartbeats = nats
        .client()
        .await
        .subscribe(worker_heartbeat_filter(ProviderKind::Substrate))
        .await?;
    let mut worker = support::worker(nats.address(), &control)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;

    tokio::time::timeout(WAIT, heartbeats.next())
        .await?
        .ok_or("no heartbeat")?;
    let pid = worker.id().ok_or("the worker already exited")?;
    let signalled = Command::new("kill").args(["-INT", &pid.to_string()]).status().await?;
    let status = tokio::time::timeout(WAIT, worker.wait()).await??;
    control_plane.abort();

    assert!(signalled.success());
    assert!(status.success());
    Ok(())
}
