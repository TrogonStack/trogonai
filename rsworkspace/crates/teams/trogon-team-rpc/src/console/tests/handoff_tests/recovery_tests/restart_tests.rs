use super::super::{Broker, Setup, assignment, enrollment, receive};
use anyhow::Result;
use async_nats::jetstream;
use std::{num::NonZeroU32, time::Duration};
use trogon_team_rpc::run_attached;
use trogonai_proto::peers::v1alpha1 as peer;

#[tokio::test]
async fn prepared_batch_survives_host_restart_with_identical_content_and_one_ack() -> Result<()> {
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
    let accepted = quinn.send(&assignment(&lead, &reviewer, "restart-1")).await?;
    let handoff_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    host.reconcile(0).await?;
    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(prepared.batch.message_ids, [handoff_id]);
    assert_eq!(prepared.messages.len(), 1);
    assert_eq!(prepared.messages[0].metadata, accepted.message);
    let stale = reviewer.attachment.attachment_ref.clone();
    // Retire the live attachment after the presentation is durable and still unacked.
    remy.detach(&peer::DetachRequest {
        attachment_ref: stale.clone(),
    })
    .await?;
    drop(remy);
    drop(quinn);
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let remy = broker.rpc("remy").await?;
    let current = remy.enroll(&enrollment("remy", "two")).await?;
    assert_eq!(reviewer.peer_id, current.peer_id);
    assert_ne!(stale, current.attachment.attachment_ref);
    assert!(
        remy.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: stale.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err()
    );
    assert!(
        remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
            attachment_ref: stale,
            batch_id: prepared.batch.batch_id.clone(),
        })
        .await
        .is_err()
    );
    assert_eq!(receive(&remy, &current).await?, prepared);
    let activity = setup.activity(&host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].handoff_id.as_deref(), Some(handoff_id));
    assert_eq!(activity.entries[0].status.as_deref(), Some("prepared"));

    let mut invocations = 0;
    let worker = run_attached(
        &remy,
        &current.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |id, _| {
            anyhow::ensure!(id == handoff_id, "unexpected recovered assignment");
            invocations += 1;
            Ok("Recovered review after host restart".to_owned())
        },
    );
    tokio::time::timeout(Duration::from_secs(10), worker).await??;
    assert_eq!(invocations, 1);
    let activity = setup.activity(&host).await?;
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.handoff_id.as_deref() == Some(handoff_id)
                && entry.status.as_deref() == Some("acknowledged"))
            .count(),
        1
    );
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to.as_deref() == Some(handoff_id))
            .count(),
        1
    );
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
