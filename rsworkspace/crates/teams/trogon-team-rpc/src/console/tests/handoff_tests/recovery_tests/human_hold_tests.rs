use super::super::{Broker, Setup, assignment, enrollment};
use anyhow::{Result, ensure};
use async_nats::jetstream;
use trogonai_proto::peers::v1alpha1 as peer;

fn blocked(attachment: &peer::EnrollResponse, condition: peer::PeerCondition) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_BLOCKED.into()),
        condition: Some(condition.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE.into()),
        ..Default::default()
    }
}

fn ready(attachment: &peer::EnrollResponse) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE.into()),
        ..Default::default()
    }
}

fn prepare_request(attachment: &peer::EnrollResponse) -> peer::PrepareBatchRequest {
    peer::PrepareBatchRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        prompt_id: None,
        expected_request_id: None,
        reserve_turn_for: None,
    }
}

fn retry_unavailable_without_batch(response: &peer::PrepareBatchResponse) -> bool {
    !response.batch.is_set()
        && response.messages.is_empty()
        && response.content_availability.and_then(|value| value.as_known())
            == Some(peer::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE)
}

fn agent_condition<'a>(
    activity: &'a trogonai_proto::teams::GetActivityResponse,
    agent_id: &str,
) -> Result<(&'a str, Option<&'a str>)> {
    let agent = activity
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_deref() == Some(agent_id))
        .ok_or_else(|| anyhow::anyhow!("missing {agent_id} presence"))?;
    Ok((
        agent
            .availability
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing {agent_id} availability"))?,
        agent.condition.as_deref(),
    ))
}

#[tokio::test]
async fn approval_and_input_holds_defer_prepare_until_ready_then_ack_once() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let mut reviewer = remy.enroll(&enrollment("remy", "one")).await?;

    remy.heartbeat(&blocked(&reviewer, peer::PeerCondition::PEER_CONDITION_APPROVAL))
        .await?;
    let accepted = quinn.send(&assignment(&lead, &reviewer, "human-hold-1")).await?;
    let handoff_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    host.reconcile(0).await?;

    let activity = setup.activity(&host).await?;
    assert_eq!(agent_condition(&activity, "remy")?, ("blocked", Some("approval")));
    ensure!(
        retry_unavailable_without_batch(&remy.prepare_batch(&prepare_request(&reviewer)).await?),
        "approval hold must withhold fresh preparation"
    );

    remy.heartbeat(&ready(&reviewer)).await?;
    let prepared = remy.prepare_batch(&prepare_request(&reviewer)).await?;
    assert!(prepared.batch.is_set());
    assert_eq!(prepared.batch.message_ids, [handoff_id]);
    assert_eq!(prepared.messages.len(), 1);
    assert_eq!(prepared.messages[0].metadata, accepted.message);
    assert_eq!(
        prepared.content_availability.and_then(|value| value.as_known()),
        Some(peer::ContentAvailability::CONTENT_AVAILABILITY_AVAILABLE)
    );
    let activity = setup.activity(&host).await?;
    assert_eq!(
        activity
            .entries
            .iter()
            .find(|entry| entry.handoff_id.as_deref() == Some(handoff_id))
            .and_then(|entry| entry.status.as_deref()),
        Some("prepared")
    );

    remy.heartbeat(&blocked(&reviewer, peer::PeerCondition::PEER_CONDITION_INPUT))
        .await?;
    let activity = setup.activity(&host).await?;
    assert_eq!(agent_condition(&activity, "remy")?, ("blocked", Some("input")));
    ensure!(
        retry_unavailable_without_batch(&remy.prepare_batch(&prepare_request(&reviewer)).await?),
        "input hold must withhold the cached batch"
    );

    let reservation = prepare_request(&reviewer).with_reserve_turn_for(handoff_id);
    assert!(remy.prepare_batch(&reservation).await.is_err_and(super::denied));

    // A transport reconnect within the lease keeps the attachment and its wait.
    let stale = reviewer.attachment.attachment_ref.clone();
    drop(remy);
    let remy = broker.rpc("remy").await?;
    reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    assert_eq!(reviewer.attachment.attachment_ref, stale);
    assert!(retry_unavailable_without_batch(
        &remy.prepare_batch(&prepare_request(&reviewer)).await?
    ));
    remy.detach(&peer::DetachRequest {
        attachment_ref: stale.clone(),
    })
    .await?;
    reviewer = remy.enroll(&enrollment("remy", "two")).await?;
    assert_ne!(reviewer.attachment.attachment_ref.generation, stale.generation);
    remy.heartbeat(&blocked(&reviewer, peer::PeerCondition::PEER_CONDITION_INPUT))
        .await?;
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
    ensure!(
        retry_unavailable_without_batch(&remy.prepare_batch(&prepare_request(&reviewer)).await?),
        "the new connector must be able to reassert the input wait"
    );

    remy.heartbeat(&ready(&reviewer)).await?;
    let resumed = remy.prepare_batch(&prepare_request(&reviewer)).await?;
    assert_eq!(resumed, prepared);
    assert!(remy.prepare_batch(&reservation).await.is_err_and(super::denied));
    let receipt = remy
        .prepare_batch(&prepare_request(&reviewer).with_reserve_turn_for(handoff_id))
        .await?;
    assert_eq!(
        receipt,
        peer::PrepareBatchResponse::default().with_reserved_turn_attempt(1)
    );
    remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        batch_id: prepared.batch.batch_id.clone(),
    })
    .await?;
    assert!(
        remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
            attachment_ref: stale,
            batch_id: prepared.batch.batch_id.clone(),
        })
        .await
        .is_err()
    );
    let idle = remy.prepare_batch(&prepare_request(&reviewer)).await?;
    assert!(!idle.batch.is_set());
    assert!(idle.messages.is_empty());

    let activity = setup.activity(&host).await?;
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| {
                entry.handoff_id.as_deref() == Some(handoff_id) && entry.status.as_deref() == Some("acknowledged")
            })
            .count(),
        1
    );
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
