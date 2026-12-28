mod fairness_tests;
mod status_tests;

use super::super::super::{denied, receive};
use super::claimed_fixture::PRIVATE;
use super::*;
use std::time::Duration;
use trogonai_proto::peers::v1alpha1 as peer;

fn conflict(error: trogon_peer_nats::PeerRpcClientError) -> bool {
    matches!(
        error,
        trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if fault.code().code() == trogonai_proto::google::rpc::Code::ABORTED
    )
}

fn no_worker(error: trogon_peer_nats::PeerRpcClientError) -> bool {
    matches!(
        error,
        trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if fault.code().code() == trogonai_proto::google::rpc::Code::NOT_FOUND
    )
}

fn without_private(body: &[u8]) {
    assert!(!String::from_utf8_lossy(body).contains(PRIVATE));
}

fn role_target() -> peer::PrivateRoleTarget {
    peer::PrivateRoleTarget {
        role_id: Some("reviewer".into()),
        budget: Some(3),
        required_capabilities: vec!["verify".into()],
    }
}

pub(super) fn deferred_role_send(from: &peer::EnrollResponse, key: &str, queue_for_seconds: u32) -> peer::SendRequest {
    peer::SendRequest {
        attachment_ref: from.attachment.attachment_ref.clone(),
        recipient_peer_id: None,
        idempotency_key: Some(key.into()),
        text: Some(PRIVATE.into()),
        private_role: role_target().into(),
        queue_for_seconds: Some(queue_for_seconds),
        ..Default::default()
    }
}

fn role_send_without_queue(from: &peer::EnrollResponse, key: &str) -> peer::SendRequest {
    peer::SendRequest {
        attachment_ref: from.attachment.attachment_ref.clone(),
        recipient_peer_id: None,
        idempotency_key: Some(key.into()),
        text: Some(PRIVATE.into()),
        private_role: role_target().into(),
        queue_for_seconds: None,
        ..Default::default()
    }
}

fn ready_role(attachment: &peer::EnrollResponse, role: &str, budget: u64) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
        private_role_id: Some(role.into()),
        private_max_budget: Some(budget),
        ..Default::default()
    }
}

fn busy_role(attachment: &peer::EnrollResponse) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
        private_role_id: None,
        private_max_budget: None,
        ..Default::default()
    }
}

fn assert_deferred(receipt: &peer::SendResponse) {
    assert!(!receipt.message.is_set());
    let now = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default();
    assert!(receipt.queued_until_ms.is_some_and(|until| until > now));
}

#[tokio::test]
async fn deferred_private_role_survives_host_replacement_and_late_grant_over_tls() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;

    let first = deferred_role_send(&lead, "deferred-role-1", 30);
    assert!(
        quinn
            .send(&role_send_without_queue(&lead, "immediate-miss"))
            .await
            .is_err_and(no_worker)
    );

    let deferred = quinn.send(&first).await?;
    assert_deferred(&deferred);
    assert_eq!(quinn.send(&first).await?, deferred);

    let mut changed_body = first.clone();
    changed_body.text = Some("Different private body".into());
    assert!(quinn.send(&changed_body).await.is_err_and(conflict));

    let mut changed_role = first.clone();
    changed_role.private_role = peer::PrivateRoleTarget {
        role_id: Some("reviewer".into()),
        budget: Some(4),
        required_capabilities: vec!["verify".into()],
    }
    .into();
    assert!(quinn.send(&changed_role).await.is_err_and(conflict));

    let mut without_queue = first.clone();
    without_queue.queue_for_seconds = None;
    assert!(quinn.send(&without_queue).await.is_err_and(conflict));

    let mut direct = first.clone();
    direct.recipient_peer_id = reviewer.peer_id.clone();
    direct.private_role = Default::default();
    assert!(quinn.send(&direct).await.is_err());
    direct.queue_for_seconds = None;
    assert!(quinn.send(&direct).await.is_err_and(conflict));
    let mut extended = first.clone();
    extended.queue_for_seconds = Some(300);
    assert!(quinn.send(&extended).await.is_err_and(conflict));
    assert_eq!(quinn.send(&first).await?, deferred);
    let idle = operator.activity(&setup, &host).await?;
    without_private(&idle.encode_to_vec());
    assert!(idle.entries.is_empty());

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop original host"))?;
    drop(host);
    service.drain().await?;
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&replacement).await?;
    setup.js.query_account().await?;
    assert_eq!(quinn.send(&first).await?, deferred);

    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    assert_eq!(quinn.send(&first).await?, deferred);
    setup.grant("sage").await?;
    sage.heartbeat(&ready_role(&helper, "reviewer", 3)).await?;

    tokio::time::sleep(Duration::from_secs(2)).await;
    host.reconcile(0).await?;

    let accepted = quinn.send(&first).await?;
    assert!(accepted.message.is_set());
    assert!(accepted.queued_until_ms.is_none());
    assert_eq!(quinn.send(&first).await?, accepted);
    assert_eq!(accepted.message.recipient_peer_id, helper.peer_id);

    let sage_id = helper
        .peer_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing sage peer"))?;
    let remy_id = reviewer
        .peer_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing remy peer"))?;
    assert_eq!(accepted.message.recipient_peer_id.as_deref(), Some(sage_id.as_str()));

    host.reconcile(1).await?;

    let message_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing accepted message id"))?;

    let sage_batch = receive(&sage, &helper).await?;
    assert_eq!(sage_batch.batch.message_ids, [message_id]);
    assert_eq!(sage_batch.messages.len(), 1);
    assert_eq!(sage_batch.messages[0].text.as_deref(), Some(PRIVATE));

    let remy_batch = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert!(!remy_batch.batch.is_set());
    assert!(remy_batch.messages.is_empty());

    assert!(
        remy.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: helper.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );
    assert!(
        sage.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );

    let lead_id = trogon_peer::PeerId::parse(lead.peer_id.as_deref().ok_or_else(|| anyhow::anyhow!("lead"))?)?;
    let sage_peer = trogon_peer::PeerId::parse(&sage_id)?;
    let remy_peer = trogon_peer::PeerId::parse(&remy_id)?;
    let store = setup.peer_store().await?;
    let sender = store.history(&lead_id).await?;
    let sage_history = store.history(&sage_peer).await?;
    let remy_history = store.history(&remy_peer).await?;
    drop(store);
    assert_eq!(sender.state().outbox.len(), 1);
    assert_eq!(sender.state().outbox[0].message.message_id.as_deref(), Some(message_id));
    assert_eq!(sage_history.state().inbox.len(), 1);
    assert_eq!(
        sage_history.state().inbox[0].message.message_id.as_deref(),
        Some(message_id)
    );
    assert!(remy_history.state().inbox.is_empty());

    let activity = operator.activity(&setup, &host).await?;
    without_private(&activity.encode_to_vec());
    assert_eq!(activity.entries.len(), 1);
    let entry = &activity.entries[0];
    assert_eq!(entry.handoff_id.as_deref(), Some(message_id));
    assert_eq!(entry.sender_agent_id.as_deref(), Some("quinn"));
    assert_eq!(entry.recipient_agent_id.as_deref(), Some("sage"));
    let terms = entry
        .requested_work
        .as_option()
        .ok_or_else(|| anyhow::anyhow!("missing role selector"))?;
    assert_eq!(terms.role_id.as_deref(), Some("reviewer"));
    assert_eq!(terms.budget, Some(3));
    assert_eq!(terms.required_capabilities, ["verify"]);

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn deferred_private_role_refuses_lease_loss_and_expired_queue_over_tls() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;

    let short = deferred_role_send(&lead, "deferred-expire-1", 2);
    let expired_receipt = quinn.send(&short).await?;
    assert_deferred(&expired_receipt);
    assert_eq!(quinn.send(&short).await?, expired_receipt);

    tokio::time::sleep(Duration::from_secs(3)).await;
    setup.grant("remy").await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    host.reconcile(0).await?;

    // An expired deferred request never becomes an accepted message on its own.
    let remy_empty = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert!(!remy_empty.batch.is_set());
    remy.heartbeat(&busy_role(&reviewer)).await?;
    assert!(
        quinn
            .send(&role_send_without_queue(&lead, "deferred-expire-1"))
            .await
            .is_err_and(conflict)
    );

    let durable = deferred_role_send(&lead, "deferred-authority-1", 60);
    let pending = quinn.send(&durable).await?;
    assert_deferred(&pending);

    // Authority loss while the deferred receipt is still live fails closed.
    peers
        .stop()
        .await
        .map_err(|_| anyhow::anyhow!("stop peers for outage"))?;
    service.drain().await?;
    assert!(quinn.send(&durable).await.is_err());
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&replacement).await?;
    setup.js.query_account().await?;
    assert_eq!(quinn.send(&durable).await?, pending);

    quinn
        .detach(&peer::DetachRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
        })
        .await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    host.reconcile(0).await?;
    // A detached attachment cannot continue the deferred key.
    assert!(quinn.send(&durable).await.is_err_and(denied));

    let lead = quinn.enroll(&enrollment("quinn", "two")).await?;
    let mut resumed = durable.clone();
    resumed.attachment_ref = lead.attachment.attachment_ref.clone();
    assert_eq!(quinn.send(&resumed).await?, pending);

    let activity = operator.activity(&setup, &host).await?;
    without_private(&activity.encode_to_vec());
    assert!(activity.entries.is_empty());

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn revoked_sender_cannot_dispatch_a_queued_role_request() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let remy = broker.rpc("remy").await?;
    let quinn = broker.rpc("quinn").await?;
    let sender = remy.enroll(&enrollment("remy", "one")).await?;
    let recipient = quinn.enroll(&enrollment("quinn", "one")).await?;
    let request = deferred_role_send(&sender, "revoked-sender", 60);
    assert_deferred(&remy.send(&request).await?);
    let check = peer::StatusRequest {
        attachment_ref: sender.attachment.attachment_ref.clone(),
        idempotency_key: request.idempotency_key.clone(),
    };
    assert!(remy.status(&check).await?.queued_until_ms.is_some());
    setup.remove_remy().await?;
    assert!(remy.status(&check).await.is_err_and(denied));
    setup.grant("quinn").await?;
    quinn.heartbeat(&ready_role(&recipient, "reviewer", 3)).await?;
    host.reconcile(0).await?;
    host.reconcile(1).await?;
    assert!(remy.send(&request).await.is_err_and(denied));
    let id = trogon_peer::PeerId::parse(sender.peer_id.ok_or_else(|| anyhow::anyhow!("missing sender"))?)?;
    let store = setup.peer_store().await?;
    assert!(store.history(&id).await?.state().outbox.is_empty());
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
