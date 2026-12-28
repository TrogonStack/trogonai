mod backpressure_tests;
mod busy_tests;
mod human_hold_tests;
mod intake_tests;
mod restart_tests;
mod three_session_tests;
mod turn_budget_tests;
mod wake_coalescing_tests;

use super::{Broker, Setup, assignment, denied, enrollment, receive};
use anyhow::{Result, ensure};
use async_nats::jetstream;
use std::{num::NonZeroU32, time::Duration};
use trogon_team_rpc::run_attached;
use trogonai_proto::peers::v1alpha1::{DeliveryCapability, RosterRequest, StatusRequest};

#[tokio::test]
async fn reconnect_skips_committed_reply_and_acknowledges_one_more_turn() -> Result<()> {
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
    let first = quinn.send(&assignment(&lead, &reviewer, "first")).await?;
    let second = quinn.send(&assignment(&lead, &reviewer, "second")).await?;
    let first_id = first
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("first"))?;
    let second_id = second
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("second"))?;
    let mut reply = assignment(&reviewer, &lead, &format!("managed-reply-{first_id}"));
    assert!(remy.send(&reply).await.is_err_and(denied));
    host.reconcile(0).await?;
    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(prepared.batch.message_ids, [first_id]);
    // A reply committed on the final permitted turn must remain recoverable
    // without another reservation or a repeated prompt.
    for _ in 0..trogon_peer::MANAGED_TURN_LIMIT {
        trogon_team_rpc::reserve_managed_turn(&remy, &reviewer.attachment.attachment_ref, first_id).await?;
    }
    reply.reply_to_message_id = Some(first_id.to_owned());
    reply.text = Some("First review committed".into());
    remy.send(&reply).await?;
    let saved = remy
        .status(&StatusRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            idempotency_key: reply.idempotency_key.clone(),
        })
        .await?;
    assert!(saved.request_batch.is_set());
    assert_eq!((saved.reserved_turns, saved.turn_limit), (None, None));
    // Simulate process loss after the reply commit but before acknowledgment.
    drop(remy);
    let remy = broker.rpc("remy").await?;
    // Another connector cannot steal an unexpired lease. The current one can reconnect.
    assert!(remy.enroll(&enrollment("remy", "two")).await.is_err());
    let current = remy.enroll(&enrollment("remy", "one")).await?;
    assert_eq!(receive(&remy, &current).await?, prepared);
    let mut invocations = 0;
    let worker = run_attached(
        &remy,
        &current.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |id, _| {
            ensure!(id == second_id, "repeated an already committed review");
            invocations += 1;
            Ok("Second review committed".to_owned())
        },
    );
    tokio::time::timeout(Duration::from_secs(10), worker).await??;
    assert_eq!(invocations, 1);
    let activity = setup.activity(&host).await?;
    for id in [first_id, second_id] {
        assert_eq!(
            activity
                .entries
                .iter()
                .filter(|item| item.reply_to.as_deref() == Some(id))
                .count(),
            1
        );
        assert!(
            activity
                .entries
                .iter()
                .any(|item| item.handoff_id.as_deref() == Some(id) && item.status.as_deref() == Some("acknowledged"))
        );
    }
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}

#[tokio::test]
async fn empty_turn_does_not_acknowledge_or_create_a_reply() -> Result<()> {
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
    let accepted = quinn.send(&assignment(&lead, &reviewer, "empty")).await?;
    host.reconcile(0).await?;
    let mut calls = 0;
    let worker = run_attached(
        &remy,
        &reviewer.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |_, _| {
            calls += 1;
            Ok("  ".to_owned())
        },
    );
    assert!(tokio::time::timeout(Duration::from_secs(8), worker).await?.is_err());
    assert_eq!(calls, 1);
    let activity = setup.activity(&host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].status.as_deref(), Some("prepared"));
    let next = remy.enroll(&enrollment("remy", "one")).await?;
    let replay = receive(&remy, &next).await?;
    assert_eq!(replay.messages[0].metadata, accepted.message);
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}

#[tokio::test]
async fn originating_acp_session_consumes_the_exact_reply_without_a_reply_loop() -> Result<()> {
    let task = super::agent::assignment_text().await?;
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
    let mut send = assignment(&lead, &reviewer, "round-trip");
    send.text = Some(task.clone());
    let request = quinn.send(&send).await?;
    host.reconcile(0).await?;
    let (mut review, reviewed) =
        super::agent::reviewer(broker.reviewer().await?, broker.service().await?, task).await?;
    let worker = run_attached(
        &remy,
        &reviewer.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |id, frame| review.prompt(id, frame).await,
    );
    tokio::time::timeout(Duration::from_secs(115), worker).await??;
    let expected = reviewed.await??;
    host.reconcile(1).await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let (mut receive, received) = super::agent::lead(broker.lead().await?, broker.service().await?, expected).await?;
    let worker = run_attached(
        &quinn,
        &lead.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |id, frame| receive.prompt(id, frame).await,
    );
    tokio::time::timeout(Duration::from_secs(115), worker).await??;
    received.await??;
    host.reconcile(2).await?;
    let activity = setup.activity(&host).await?;
    assert_eq!(activity.entries.len(), 2);
    assert!(
        activity
            .entries
            .iter()
            .all(|entry| entry.status.as_deref() == Some("acknowledged"))
    );
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.reply_to == request.message.message_id)
            .count(),
        1
    );
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}

#[tokio::test]
async fn running_worker_advertises_idle_wake_before_any_assignment() -> Result<()> {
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
    let observed = async || -> Result<DeliveryCapability> {
        let roster = quinn
            .roster(&RosterRequest {
                attachment_ref: lead.attachment.attachment_ref.clone(),
                ..Default::default()
            })
            .await?;
        roster
            .peers
            .iter()
            .find(|peer| peer.peer_id == reviewer.peer_id)
            .and_then(|peer| peer.delivery_capability)
            .and_then(|value| value.as_known())
            .ok_or_else(|| anyhow::anyhow!("missing reviewer capability"))
    };
    assert_eq!(
        observed().await?,
        DeliveryCapability::DELIVERY_CAPABILITY_ON_USER_PROMPT
    );
    let worker = run_attached(
        &remy,
        &reviewer.attachment.attachment_ref,
        NonZeroU32::MIN,
        async |_, _| anyhow::bail!("an empty inbox must not start a turn"),
    );
    let advertised = async {
        while observed().await? != DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = worker => anyhow::bail!("idle worker exited unexpectedly: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(6), advertised) => result??,
    }
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
