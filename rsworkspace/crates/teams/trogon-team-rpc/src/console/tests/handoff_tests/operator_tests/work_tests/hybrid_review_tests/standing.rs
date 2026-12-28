use super::*;
use trogon_team_nats::{PrivateOfferPolicy, PrivateOfferScope};
use trogon_team_rpc::{PrivateRole, wait_for_private_role};

pub(super) fn remy_to_sage_policy() -> Result<PrivateOfferPolicy> {
    let now = u64::try_from(chrono::Utc::now().timestamp_millis())?;
    Ok(PrivateOfferPolicy {
        scope: PrivateOfferScope {
            tenant_id: setup::tenant().value,
            project_id: setup::project().value,
            team_id: "checkout".into(),
            sender_agent_id: "remy".into(),
            recipient_agent_id: "sage".into(),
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

pub(super) fn role_check(from: &peer::EnrollResponse, key: &str) -> peer::SendRequest {
    peer::SendRequest {
        attachment_ref: from.attachment.attachment_ref.clone(),
        recipient_peer_id: None,
        idempotency_key: Some(key.into()),
        text: Some(CHECK.into()),
        private_role: peer::PrivateRoleTarget {
            role_id: Some("reviewer".into()),
            budget: Some(3),
            required_capabilities: vec!["verify".into()],
        }
        .into(),
        ..Default::default()
    }
}

pub(super) fn ready_role(attachment: &peer::EnrollResponse, role: &str, budget: u64) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
        private_role_id: Some(role.into()),
        private_max_budget: Some(budget),
        ..Default::default()
    }
}

pub(super) async fn claim(
    sage_work: &trogon_team_rpc::WorkRpcClient,
    private: &str,
    setup: &Setup,
    helper: &peer::EnrollResponse,
    sage: &trogon_peer_nats::PeerRpcClient,
    check_id: &str,
    policy_revision: u64,
) -> Result<ClaimedAssignment> {
    let task = crate::handoff::automatic_task_id(check_id);
    assert_eq!(
        setup.task_actors(&task).await?,
        [("service".into(), "team-private-offers".into())]
    );
    assert_eq!(setup.task_policy_revision(&task).await?, policy_revision);
    let offers = sage_work.list_eligible_work(&list()).await?;
    assert_eq!(offers.offers.len(), 1);
    assert_eq!(offers.offers[0].task_id.as_deref(), Some(task.as_str()));
    assert_eq!(offers.offers[0].private_only, Some(true));
    assert_eq!(offers.offers[0].private_request_ready, Some(true));
    without_private(&offers.encode_to_vec(), private);
    without_private(&offers.encode_to_vec(), CHECK);
    // Generic ClaimWork skips private-only offers; the private role path is required.
    assert!(
        trogon_team_rpc::claim_next_for_role(sage_work, setup::project(), setup::team(), "reviewer", 3)
            .await?
            .is_none()
    );
    let held = wait_for_private_role(
        sage_work,
        sage,
        &helper.attachment.attachment_ref,
        PrivateRole {
            project: setup::project(),
            team: setup::team(),
            role: "reviewer".into(),
            maximum_budget: NonZeroU64::new(3).ok_or_else(|| anyhow::anyhow!("budget"))?,
            wait: Duration::from_secs(15),
        },
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("missing sage private claim"))?;
    assert_eq!(held.task.task_id.as_deref(), Some(task.as_str()));
    assert_eq!(held.fencing_token.get(), 1);
    Ok(held)
}
