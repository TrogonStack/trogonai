use super::super::{Broker, Setup, assignment, enrollment};
use anyhow::{Result, ensure};
use async_nats::jetstream;
use std::{
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;
use trogon_team_rpc::run_attached;
use trogonai_proto::peers::v1alpha1::{DeliveryCapability, PeerAvailability, RosterRequest};

#[tokio::test]
async fn busy_turn_blocks_second_delivery_then_resumes_one_prompt_each() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;

    let first = quinn.send(&assignment(&lead, &reviewer, "busy-1")).await?;
    let first_id = first
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("first"))?;
    host.reconcile(0).await?;

    let prompted = Arc::new(Mutex::new(Vec::<String>::new()));
    let (held_tx, held_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let mut held = Some(held_tx);
    let mut release = Some(release_rx);
    let seen = prompted.clone();
    let expected_first = first_id.clone();

    let worker = run_attached(
        &remy,
        &reviewer.attachment.attachment_ref,
        NonZeroU32::new(2).ok_or_else(|| anyhow::anyhow!("budget"))?,
        async move |id, _| {
            let n = {
                let mut ids = seen.lock().map_err(|_| anyhow::anyhow!("prompt log"))?;
                ids.push(id.to_owned());
                ids.len()
            };
            if n == 1 {
                ensure!(id == expected_first, "first prompt id");
                held.take()
                    .ok_or_else(|| anyhow::anyhow!("held once"))?
                    .send(())
                    .map_err(|_| anyhow::anyhow!("held observer gone"))?;
                release
                    .take()
                    .ok_or_else(|| anyhow::anyhow!("release once"))?
                    .await
                    .map_err(|_| anyhow::anyhow!("release dropped"))?;
                Ok("First review while held".to_owned())
            } else {
                ensure!(n == 2 && id != expected_first, "exactly one resume prompt");
                Ok("Second review after resume".to_owned())
            }
        },
    );
    tokio::pin!(worker);

    tokio::select! {
        result = &mut worker => anyhow::bail!("worker exited before first hold: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), held_rx) => {
            result.map_err(|_| anyhow::anyhow!("first prompt never held"))??;
        }
    }
    assert_eq!(prompted.lock().map_err(|_| anyhow::anyhow!("prompt log"))?.len(), 1);

    let busy = async {
        let mut ticks = tokio::time::interval(Duration::from_millis(100));
        loop {
            ticks.tick().await;
            let roster = quinn
                .roster(&RosterRequest {
                    attachment_ref: lead.attachment.attachment_ref.clone(),
                    ..Default::default()
                })
                .await?;
            let peer = roster
                .peers
                .iter()
                .find(|peer| peer.peer_id == reviewer.peer_id)
                .ok_or_else(|| anyhow::anyhow!("missing reviewer"))?;
            if peer.availability.and_then(|value| value.as_known()) == Some(PeerAvailability::PEER_AVAILABILITY_BUSY)
                && peer.delivery_capability.and_then(|value| value.as_known())
                    == Some(DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE)
            {
                return Ok::<_, anyhow::Error>(());
            }
        }
    };
    tokio::select! {
        result = &mut worker => anyhow::bail!("worker exited while advertising busy: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(8), busy) => result??,
    }

    let second = quinn.send(&assignment(&lead, &reviewer, "busy-2")).await?;
    let second_id = second
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("second"))?;
    host.reconcile(1).await?;

    let stalled = async {
        let mut ticks = tokio::time::interval(Duration::from_millis(100));
        loop {
            ticks.tick().await;
            ensure!(
                prompted.lock().map_err(|_| anyhow::anyhow!("prompt log"))?.len() == 1,
                "concurrent delivery while busy"
            );
            let activity = setup.activity(&host).await?;
            let first_status = activity
                .entries
                .iter()
                .find(|entry| entry.handoff_id.as_deref() == Some(first_id.as_str()))
                .and_then(|entry| entry.status.as_deref());
            let second_status = activity
                .entries
                .iter()
                .find(|entry| entry.handoff_id.as_deref() == Some(second_id.as_str()))
                .and_then(|entry| entry.status.as_deref());
            ensure!(
                first_status == Some("prepared"),
                "acked first while busy: {first_status:?}"
            );
            ensure!(
                activity
                    .entries
                    .iter()
                    .filter(|entry| entry.reply_to.as_deref() == Some(first_id.as_str()))
                    .count()
                    == 0,
                "reply committed before release"
            );
            if second_status == Some("queued") {
                return Ok::<_, anyhow::Error>(());
            }
        }
    };
    tokio::select! {
        result = &mut worker => anyhow::bail!("worker exited while second stayed queued: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(8), stalled) => result??,
    }
    assert_eq!(prompted.lock().map_err(|_| anyhow::anyhow!("prompt log"))?.len(), 1);

    release_tx
        .send(())
        .map_err(|_| anyhow::anyhow!("held prompt dropped"))?;
    tokio::time::timeout(Duration::from_secs(15), worker).await??;

    let ids = prompted.lock().map_err(|_| anyhow::anyhow!("prompt log"))?.clone();
    assert_eq!(ids, [first_id.clone(), second_id.clone()]);

    let activity = setup.activity(&host).await?;
    for id in [first_id.as_str(), second_id.as_str()] {
        assert_eq!(
            activity
                .entries
                .iter()
                .filter(|entry| {
                    entry.handoff_id.as_deref() == Some(id) && entry.status.as_deref() == Some("acknowledged")
                })
                .count(),
            1
        );
        assert_eq!(
            activity
                .entries
                .iter()
                .filter(|entry| entry.reply_to.as_deref() == Some(id))
                .count(),
            1
        );
    }
    assert!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to.is_some())
            .all(|entry| {
                !activity
                    .entries
                    .iter()
                    .any(|other| other.reply_to.as_deref() == entry.handoff_id.as_deref())
            })
    );

    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
