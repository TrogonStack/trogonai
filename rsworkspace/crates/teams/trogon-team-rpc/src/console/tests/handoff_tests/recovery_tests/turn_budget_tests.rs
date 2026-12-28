use super::super::{Broker, Setup, assignment, enrollment};
use anyhow::{Result, ensure};
use async_nats::jetstream;
use std::{num::NonZeroU32, time::Duration};
use trogon_team_rpc::run_attached;
use trogonai_proto::peers::v1alpha1 as peer;

async fn fail_one_turn(
    remy: &trogon_peer_nats::PeerRpcClient,
    attachment: &peer::AttachmentRef,
    handoff_id: &str,
) -> Result<()> {
    let mut calls = 0;
    let worker = run_attached(remy, attachment, NonZeroU32::MIN, async |id, _| {
        ensure!(id == handoff_id, "unexpected recovered assignment");
        calls += 1;
        anyhow::bail!("simulated ACP turn failure")
    });
    let err = tokio::time::timeout(Duration::from_secs(10), worker)
        .await?
        .expect_err("failed ACP turn must stop the worker");
    ensure!(
        !err.to_string().contains("turn budget exhausted"),
        "budget spent before three failed turns"
    );
    ensure!(calls == 1, "prompt must run exactly once per failed attempt");
    Ok(())
}

#[tokio::test]
async fn three_failed_acp_turns_stay_exhausted_after_worker_and_host_restart() -> Result<()> {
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
    let first_generation = reviewer.attachment.attachment_ref.generation;
    let accepted = quinn.send(&assignment(&lead, &reviewer, "turn-budget-1")).await?;
    let handoff_id = accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    host.reconcile(0).await?;

    let entry = &setup.activity(&host).await?.entries[0];
    assert_eq!((entry.reserved_turns, entry.turn_limit), (Some(0), Some(3)));
    fail_one_turn(&remy, &reviewer.attachment.attachment_ref, &handoff_id).await?;

    let entry = &setup.activity(&host).await?.entries[0];
    assert_eq!((entry.reserved_turns, entry.turn_limit), (Some(1), Some(3)));
    assert_eq!(entry.status.as_deref(), Some("prepared"));

    // Same connector reconnect keeps the unacknowledged singleton visible.
    let remy = broker.rpc("remy").await?;
    let reconnect = remy.enroll(&enrollment("remy", "one")).await?;
    assert_eq!(reconnect.peer_id, reviewer.peer_id);
    assert_eq!(reconnect.attachment.attachment_ref.generation, first_generation);
    fail_one_turn(&remy, &reconnect.attachment.attachment_ref, &handoff_id).await?;

    remy.detach(&peer::DetachRequest {
        attachment_ref: reconnect.attachment.attachment_ref.clone(),
    })
    .await?;
    drop(remy);
    drop(quinn);
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    drop(host);
    service.drain().await?;

    // Durable Peer state must survive host replacement before the third spend.
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let remy = broker.rpc("remy").await?;
    let restarted = remy.enroll(&enrollment("remy", "two")).await?;
    assert_eq!(restarted.peer_id, reviewer.peer_id);
    assert_ne!(restarted.attachment.attachment_ref.generation, first_generation);
    let second_generation = restarted.attachment.attachment_ref.generation;
    let entry = &setup.activity(&host).await?.entries[0];
    assert_eq!((entry.reserved_turns, entry.turn_limit), (Some(2), Some(3)));
    fail_one_turn(&remy, &restarted.attachment.attachment_ref, &handoff_id).await?;

    remy.detach(&peer::DetachRequest {
        attachment_ref: restarted.attachment.attachment_ref.clone(),
    })
    .await?;
    let exhausted = remy.enroll(&enrollment("remy", "three")).await?;
    assert_ne!(exhausted.attachment.attachment_ref.generation, first_generation);
    assert_ne!(exhausted.attachment.attachment_ref.generation, second_generation);

    let mut calls = 0;
    let worker = run_attached(
        &remy,
        &exhausted.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |_, _| {
            calls += 1;
            anyhow::bail!("exhausted budget must not call prompt")
        },
    );
    let err = tokio::time::timeout(Duration::from_secs(10), worker)
        .await?
        .expect_err("fourth worker must refuse the exhausted message");
    ensure!(calls == 0, "exhausted budget must not call prompt");
    ensure!(
        err.to_string().contains("turn budget exhausted"),
        "expected turn budget exhaustion, got {err}"
    );

    let quinn = broker.rpc("quinn").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let receipt = quinn
        .status(&peer::StatusRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            idempotency_key: Some("turn-budget-1".into()),
        })
        .await?;
    assert_eq!(receipt.message.message_id.as_deref(), Some(handoff_id.as_str()));
    assert_eq!((receipt.reserved_turns, receipt.turn_limit), (Some(3), Some(3)));
    assert_eq!(
        receipt.status.and_then(|s| s.as_known()),
        Some(peer::MessageStatus::MESSAGE_STATUS_BATCH_PREPARED)
    );
    assert!(receipt.managed_reply_id.is_none());
    assert!(receipt.work_status.is_none());

    let activity = setup.activity(&host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].reserved_turns, Some(3));
    assert_eq!(activity.entries[0].turn_limit, Some(3));
    assert_eq!(activity.entries[0].handoff_id.as_deref(), Some(handoff_id.as_str()));
    assert_eq!(activity.entries[0].status.as_deref(), Some("turns_exhausted"));
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to.as_deref() == Some(handoff_id.as_str()))
            .count(),
        0
    );
    assert_ne!(activity.entries[0].status.as_deref(), Some("acknowledged"));

    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
