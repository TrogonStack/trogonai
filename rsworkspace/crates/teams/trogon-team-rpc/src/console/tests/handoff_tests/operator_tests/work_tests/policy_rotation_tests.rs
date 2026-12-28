use super::claimed_fixture::PRIVATE;
use super::*;
use crate::console::constants::CONTROL;
use trogon_team_nats::{PrivateOfferPolicies, PrivateOfferPolicy, PrivateOfferScope};
use trogonai_proto::peers::v1alpha1 as peer;

fn policy(agent: &str, valid_from_ms: u64) -> PrivateOfferPolicy {
    PrivateOfferPolicy {
        scope: PrivateOfferScope {
            tenant_id: "demo".into(),
            project_id: setup::project().value,
            team_id: "checkout".into(),
            sender_agent_id: "quinn".into(),
            recipient_agent_id: agent.into(),
            role_id: "reviewer".into(),
        },
        sender_revision: 1,
        recipient_revision: 1,
        max_budget: 3,
        required_capabilities: vec!["verify".into()],
        valid_from_ms,
        expires_at_ms: valid_from_ms + 300_000,
    }
}

fn private_request(lead: &peer::EnrollResponse, key: &str) -> peer::SendRequest {
    peer::SendRequest {
        attachment_ref: lead.attachment.attachment_ref.clone(),
        idempotency_key: Some(key.into()),
        text: Some(PRIVATE.into()),
        private_role: peer::PrivateRoleTarget {
            role_id: Some("reviewer".into()),
            budget: Some(3),
            required_capabilities: vec!["verify".into()],
        }
        .into(),
        ..Default::default()
    }
}

fn ready(attachment: &peer::EnrollResponse) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
        private_role_id: Some("reviewer".into()),
        private_max_budget: Some(3),
        ..Default::default()
    }
}

#[tokio::test]
async fn live_policy_rotation_skips_older_acceptance_and_offers_fresh_request_after_restart() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host_options(false, true).await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    let app = operator.router(&setup, &host);
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    setup.grant("remy").await?;

    let started = u64::try_from(chrono::Utc::now().timestamp_millis())?;
    let original = policy("remy", started - 2_000);
    let policies = PrivateOfferPolicies::open(&setup.js).await?;
    let revision = policies.publish(&original).await?;
    remy.heartbeat(&ready(&reviewer)).await?;

    let stale = private_request(&lead, "rotate-stale");
    let stale_receipt = quinn.send(&stale).await?;
    let stale_id = stale_receipt
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing stale message"))?;
    let control = |version, action: &str, handoff: &str| ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(handoff.into()),
        expected_revision: Some(version),
        action: Some(action.into()),
        reason: Some("Inspect policy rotation".into()),
        request_id: Some(format!("rotate-{handoff}-{version}")),
    };
    send(
        &app,
        &operator,
        CONTROL,
        "",
        &control(1, "pause", &stale_id),
        StatusCode::OK,
    )
    .await?;
    host.reconcile(0).await?;
    let stale_task = crate::handoff::automatic_task_id(&stale_id);
    assert!(setup.task_actors(&stale_task).await?.is_empty());

    // Both configured windows cover the older request. Only the actual
    // publication time of the replacement rules it out.
    let replacement = policy("remy", started - 1_000);
    let later = policies.rotate(&original, revision, &replacement).await?;
    assert!(later > revision);
    assert_eq!(
        policies.get(&replacement.scope).await?,
        Some((later, replacement.clone()))
    );

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop host"))?;
    drop(app);
    drop(host);
    service.drain().await?;
    let replacement_service = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement_service.clone())).await?;
    let host = setup.work_host_options(false, true).await?;
    let peers = host.register(&replacement_service).await?;
    let work = host.register_work(&replacement_service).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
    let policies = PrivateOfferPolicies::open(&setup.js).await?;
    assert_eq!(
        policies.get(&replacement.scope).await?,
        Some((later, replacement.clone()))
    );

    send(
        &app,
        &operator,
        CONTROL,
        "",
        &control(2, "resume", &stale_id),
        StatusCode::OK,
    )
    .await?;
    host.reconcile(1).await?;
    assert_eq!(quinn.send(&stale).await?, stale_receipt);
    host.reconcile(2).await?;
    assert!(setup.task_actors(&stale_task).await?.is_empty());
    let remy_work = broker.work("remy").await?;
    let stale_offers = remy_work.list_eligible_work(&list()).await?;
    assert!(stale_offers.offers.is_empty());
    assert!(
        !stale_offers
            .encode_to_vec()
            .windows(stale_id.len())
            .any(|part| part == stale_id.as_bytes())
    );

    // Settle the older acceptance so Remy is selectable again for a fresh role send.
    send(
        &app,
        &operator,
        CONTROL,
        "",
        &control(3, "cancel", &stale_id),
        StatusCode::OK,
    )
    .await?;
    host.reconcile(3).await?;

    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    setup.grant("remy").await?;
    remy.heartbeat(&ready(&reviewer)).await?;
    let fresh = private_request(&lead, "rotate-fresh");
    let fresh_receipt = quinn.send(&fresh).await?;
    let fresh_id = fresh_receipt
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing fresh message"))?;
    host.reconcile(4).await?;
    let fresh_task = crate::handoff::automatic_task_id(&fresh_id);
    let actors = setup.task_actors(&fresh_task).await?;
    let fresh_offers = remy_work.list_eligible_work(&list()).await?;
    assert_eq!(actors, [("service".into(), "team-private-offers".into())]);
    assert_eq!(setup.task_policy_revision(&fresh_task).await?, later);
    assert_eq!(fresh_offers.offers.len(), 1);
    assert_eq!(fresh_offers.offers[0].task_id.as_deref(), Some(fresh_task.as_str()));
    assert_eq!(fresh_offers.offers[0].private_only, Some(true));
    assert_eq!(fresh_offers.offers[0].private_request_ready, Some(true));
    assert!(
        !fresh_offers
            .encode_to_vec()
            .windows(stale_id.len())
            .any(|part| part == stale_id.as_bytes())
    );
    assert!(setup.task_actors(&stale_task).await?.is_empty());

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
