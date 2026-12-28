mod delivery_review_tests;
mod exhaustion_tests;
mod human_hold_tests;
mod status_tests;

use super::claimed_fixture::PRIVATE;
use super::*;
use crate::console::constants::CONTROL;
use trogon_team_nats::{PrivateOfferPolicies, PrivateOfferPolicy, PrivateOfferScope};
use trogonai_proto::peers::v1alpha1 as peer;

fn claim_private(task_id: &str, revision: u64, attachment: &peer::AttachmentRef) -> ClaimPrivateWorkRequest {
    ClaimPrivateWorkRequest {
        claim: ClaimWorkRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            task_id: Some(task_id.into()),
            role_id: Some("reviewer".into()),
            budget: Some(3),
            expected_revision: Some(revision),
        }
        .into(),
        peer_id: attachment.peer_id.clone(),
        connector_id: attachment.connector_id.clone(),
        generation: attachment.generation,
    }
}

fn policy(agent: &str) -> Result<PrivateOfferPolicy> {
    let now = u64::try_from(chrono::Utc::now().timestamp_millis())?;
    Ok(PrivateOfferPolicy {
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
        valid_from_ms: now,
        expires_at_ms: now + 300_000,
    })
}

pub(super) async fn allow_review(setup: &Setup, agent: &str) -> Result<()> {
    PrivateOfferPolicies::open(&setup.js)
        .await?
        .publish(&policy(agent)?)
        .await?;
    Ok(())
}

#[tokio::test]
async fn standing_offer_recovers_after_restart_but_never_after_revocation() -> Result<()> {
    verify_recovery(true).await?;
    verify_recovery(false).await
}

async fn verify_recovery(revoke: bool) -> Result<()> {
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
    let policy = policy("remy")?;
    let policies = PrivateOfferPolicies::open(&setup.js).await?;
    let revision = policies.publish(&policy).await?;
    remy.heartbeat(&peer::HeartbeatRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
        private_role_id: Some("reviewer".into()),
        private_max_budget: Some(3),
        ..Default::default()
    })
    .await?;
    let request = peer::SendRequest {
        attachment_ref: lead.attachment.attachment_ref.clone(),
        idempotency_key: Some("auto-review".into()),
        text: Some(PRIVATE.into()),
        private_role: peer::PrivateRoleTarget {
            role_id: Some("reviewer".into()),
            budget: Some(3),
            required_capabilities: vec!["verify".into()],
        }
        .into(),
        ..Default::default()
    };
    let receipt = quinn.send(&request).await?;
    let id = receipt
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing message"))?;
    let control = |version, action: &str| ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(id.clone()),
        expected_revision: Some(version),
        action: Some(action.into()),
        reason: Some("Inspect pending review".into()),
        request_id: Some(format!("review-{version}")),
    };
    send(&app, &operator, CONTROL, "", &control(1, "pause"), StatusCode::OK).await?;
    host.reconcile(0).await?;
    let task = crate::handoff::automatic_task_id(&id);
    assert!(setup.task_actors(&task).await?.is_empty());
    if revoke {
        policies.revoke(&policy, revision).await?;
    }
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop host"))?;
    drop(app);
    drop(host);
    service.drain().await?;
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.work_host_options(false, true).await?;
    let peers = host.register(&replacement).await?;
    let work = host.register_work(&replacement).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
    send(&app, &operator, CONTROL, "", &control(2, "resume"), StatusCode::OK).await?;
    host.reconcile(1).await?;
    assert_eq!(quinn.send(&request).await?, receipt);
    host.reconcile(2).await?;
    let activity = operator.activity(&setup, &host).await?;
    let entry = activity
        .entries
        .iter()
        .find(|e| e.handoff_id.as_deref() == Some(&id))
        .ok_or_else(|| anyhow::anyhow!("missing activity"))?;
    assert_eq!(entry.automatic_task_id.as_deref(), (!revoke).then_some(task.as_str()));
    assert_eq!(entry.automatic_work_status.as_deref(), (!revoke).then_some("offered"));
    let actors = setup.task_actors(&task).await?;
    let offers = broker.work("remy").await?.list_eligible_work(&list()).await?;
    assert!(
        !offers
            .encode_to_vec()
            .windows(id.len())
            .any(|part| part == id.as_bytes())
    );
    if revoke {
        assert!(actors.is_empty());
        assert!(offers.offers.is_empty());
    } else {
        assert_eq!(actors, [("service".into(), "team-private-offers".into())]);
        assert_eq!(offers.offers.len(), 1);
        assert_eq!(offers.offers[0].task_id.as_deref(), Some(task.as_str()));
        assert_eq!(offers.offers[0].private_only, Some(true));
        assert_eq!(offers.offers[0].private_request_ready, Some(true));
    }
    // A human using the same deterministic task ID must never appear as the service.
    let manual = OfferPrivateWorkRequest {
        offer: OfferWorkRequest {
            correlation_id: Some(id.clone()),
            task_id: if revoke { Some(task) } else { offer().task_id },
            ..offer()
        }
        .into(),
        recipient_agent_id: Some("remy".into()),
    };
    let expected = if revoke { StatusCode::OK } else { StatusCode::CONFLICT };
    send(&app, &operator, WORK, "OfferPrivateWork", &manual, expected).await?;
    if revoke {
        let activity = operator.activity(&setup, &host).await?;
        assert!(
            activity
                .entries
                .iter()
                .all(|e| e.automatic_task_id.is_none() && e.automatic_work_status.is_none())
        );
        let current = quinn
            .status(&peer::StatusRequest {
                attachment_ref: lead.attachment.attachment_ref.clone(),
                idempotency_key: request.idempotency_key.clone(),
            })
            .await?;
        assert!(current.work_status.is_none());
    }
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
