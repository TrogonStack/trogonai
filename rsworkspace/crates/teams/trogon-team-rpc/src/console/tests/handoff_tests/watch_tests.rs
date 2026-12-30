use super::{Broker, Setup, enrollment};
#[cfg(unix)]
use anyhow::Context as _;
use anyhow::{Result, anyhow, ensure};
use async_nats::jetstream;
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
#[cfg(unix)]
use tokio::process::Command;
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::ChildStdout,
    time::timeout,
};
use trogonai_proto::peers::v1alpha1 as peer;

async fn next(lines: &mut Lines<BufReader<ChildStdout>>) -> Result<Value> {
    let line = timeout(Duration::from_secs(15), lines.next_line())
        .await??
        .ok_or_else(|| anyhow!("watch ended early"))?;
    Ok(serde_json::from_str(&line)?)
}

#[tokio::test]
async fn packaged_watch_replays_live_teammates_and_clears_on_access_loss() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(mut watch) = broker.peer_process("remy")? else {
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;

    watch
        .args(["watch", "--page-size", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut bounded = broker.peer_process("remy")?.ok_or_else(|| anyhow!("watch binary"))?;
    bounded
        .args(["watch", "--page-size", "1", "--max-snapshots", "2"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut worker = bounded.spawn()?;
    let mut lines = BufReader::new(worker.stdout.take().ok_or_else(|| anyhow!("watch stdout"))?).lines();
    let empty = json!({"state":"ok","peers":[]});
    assert_eq!(next(&mut lines).await?, empty);
    let quinn = broker.rpc("quinn").await?;
    let joined = quinn.enroll(&enrollment("quinn", "one")).await?;
    let first = next(&mut lines).await?;
    assert_eq!(first["state"], "ok");
    assert_eq!(first["peers"].as_array().map(Vec::len), Some(1));
    assert_eq!(first["peers"][0]["peer_id"].as_str(), joined.peer_id.as_deref());
    assert_eq!(first["peers"][0]["display_name"], "quinn");
    assert_eq!(first["peers"][0]["delivery_capability"], "on_user_prompt");
    ensure!(
        timeout(Duration::from_secs(8), worker.wait()).await??.success(),
        "bounded watch failed"
    );
    assert!(lines.next_line().await?.is_none());
    // A new process has no cursor or cache from the old connector.
    let mut worker = watch.spawn()?;
    let mut lines = BufReader::new(worker.stdout.take().ok_or_else(|| anyhow!("watch stdout"))?).lines();
    assert_eq!(next(&mut lines).await?, first);
    quinn
        .heartbeat(&peer::HeartbeatRequest {
            attachment_ref: joined.attachment.attachment_ref.clone(),
            availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_BLOCKED.into()),
            condition: Some(peer::PeerCondition::PEER_CONDITION_APPROVAL.into()),
            delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE.into()),
            ..Default::default()
        })
        .await?;
    let blocked = next(&mut lines).await?;
    assert_eq!(
        blocked,
        json!({"state":"ok","peers":[{
            "peer_id":joined.peer_id, "display_name":"quinn", "availability":"blocked",
            "condition":"approval", "delivery_capability":"autonomous_idle_wake"
        }]})
    );
    quinn
        .detach(&peer::DetachRequest {
            attachment_ref: joined.attachment.attachment_ref.clone(),
        })
        .await?;
    assert_eq!(next(&mut lines).await?, empty);
    let current = quinn.enroll(&enrollment("quinn", "two")).await?;
    assert_eq!(current.peer_id, joined.peer_id);
    assert_eq!(next(&mut lines).await?, first);
    // No detach. The watch must renew its own lease while the other expires.
    drop(quinn);
    assert_eq!(next(&mut lines).await?, empty);

    let quinn = broker.rpc("quinn").await?;
    quinn.enroll(&enrollment("quinn", "three")).await?;
    assert_eq!(next(&mut lines).await?, first);
    setup.remove_remy().await?;
    assert_eq!(next(&mut lines).await?, json!({"state":"unavailable","peers":[]}));
    ensure!(
        !timeout(Duration::from_secs(8), worker.wait()).await??.success(),
        "watch survived revocation"
    );
    assert!(lines.next_line().await?.is_none());
    server.stop().await.map_err(|_| anyhow!("stop peers"))?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn packaged_watch_detaches_on_sigterm_before_attachment_lease_expires() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(mut command) = broker.peer_process("remy")? else {
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;

    command
        .args(["watch", "--page-size", "1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut worker = command.spawn()?;
    // The first snapshot confirms the signal handler is active after enrollment.
    let mut lines = BufReader::new(worker.stdout.take().context("watch stdout")?).lines();
    assert_eq!(next(&mut lines).await?, json!({"state":"ok","peers":[]}));
    let live = setup.activity(&host).await?;
    assert_eq!(live.agents.len(), 1);
    let lease = live.agents[0].expires_at_ms.context("missing live lease")?;

    let pid = worker.id().context("watch exited before SIGTERM")?;
    ensure!(
        Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await?
            .success(),
        "failed to deliver SIGTERM to team-peer"
    );
    let status = timeout(Duration::from_secs(5), worker.wait())
        .await
        .context("team-peer did not exit after SIGTERM")??;
    ensure!(
        status.success(),
        "team-peer did not exit cleanly after SIGTERM: {status}"
    );

    let offline = setup.activity(&host).await?;
    assert_eq!(offline.agents.len(), 1);
    assert_eq!(offline.agents[0].agent_id.as_deref(), Some("remy"));
    assert_eq!(offline.agents[0].availability.as_deref(), Some("offline"));
    assert_eq!(offline.agents[0].expires_at_ms, Some(0));
    ensure!(
        chrono::Utc::now().timestamp_millis() < lease,
        "detach must complete before the attachment lease would expire"
    );

    server.stop().await.map_err(|_| anyhow!("stop peers"))?;
    Ok(())
}
