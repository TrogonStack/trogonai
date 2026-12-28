use super::{Broker, Setup, enrollment};
use anyhow::{Result, anyhow, ensure};
use async_nats::jetstream;
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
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
