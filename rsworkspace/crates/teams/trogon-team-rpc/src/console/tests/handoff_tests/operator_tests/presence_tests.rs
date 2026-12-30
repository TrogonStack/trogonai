use super::*;

fn ready_private_role(attachment: &peer::EnrollResponse, role: &str, budget: u64) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
        private_role_id: Some(role.into()),
        private_max_budget: Some(budget),
        ..Default::default()
    }
}

fn without_private_role(agent: &trogonai_proto::teams::ManagedAgentPresence) {
    assert!(agent.private_role_id.is_none());
    assert!(agent.private_max_budget.is_none());
}

#[tokio::test]
async fn signed_activity_shows_authorized_agent_revisions_and_drops_stale_presence() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    assert!(operator.activity(&setup, &host).await?.agents.is_empty());
    let remy = broker.rpc("remy").await?;
    let mut request = enrollment("remy", "one");
    request.display_name = Some("quinn".into());
    let enrolled = remy.enroll(&request).await?;
    remy.heartbeat(&peer::HeartbeatRequest {
        attachment_ref: enrolled.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_BLOCKED.into()),
        condition: Some(peer::PeerCondition::PEER_CONDITION_APPROVAL.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE.into()),
        ..Default::default()
    })
    .await?;
    let observed = operator.activity(&setup, &host).await?;
    assert!(observed.entries.is_empty());
    assert_eq!(observed.agents.len(), 1);
    let agent = &observed.agents[0];
    assert_eq!(agent.agent_id.as_deref(), Some("remy"));
    assert_eq!(agent.agent_revision, Some(1));
    assert_eq!(agent.availability.as_deref(), Some("blocked"));
    assert_eq!(agent.history_capacity.as_deref(), Some("available"));
    assert_eq!(agent.condition.as_deref(), Some("approval"));
    assert_eq!(agent.delivery_capability.as_deref(), Some("autonomous_idle_wake"));
    without_private_role(agent);
    assert!(
        agent
            .expires_at_ms
            .is_some_and(|ms| ms > chrono::Utc::now().timestamp_millis())
    );
    let bytes = observed.encode_to_vec();
    let text = String::from_utf8_lossy(&bytes);
    for hidden in ["quinn", "session-remy", "managed-remy", "installation-remy"] {
        assert!(!text.contains(hidden));
    }
    remy.detach(&peer::DetachRequest {
        attachment_ref: enrolled.attachment.attachment_ref.clone(),
    })
    .await?;
    let offline = operator.activity(&setup, &host).await?;
    assert_eq!(offline.agents.len(), 1);
    let agent = &offline.agents[0];
    assert_eq!(agent.availability.as_deref(), Some("offline"));
    assert_eq!(agent.history_capacity.as_deref(), Some("available"));
    assert_eq!(agent.expires_at_ms, Some(0));
    assert!(agent.condition.is_none());
    assert!(agent.delivery_capability.is_none());
    without_private_role(agent);

    let rejoined_enrollment = remy.enroll(&enrollment("remy", "two")).await?;
    let rejoined = operator.activity(&setup, &host).await?;
    assert_eq!(rejoined.agents.len(), 1);
    assert_eq!(
        rejoined.agents[0].delivery_capability.as_deref(),
        Some("on_user_prompt")
    );
    assert!(rejoined.agents[0].condition.is_none());
    without_private_role(&rejoined.agents[0]);

    // Observation mirrors a live private_role_worker heartbeat even when the
    // Project has no matching grant. Presence never grants authority.
    remy.heartbeat(&ready_private_role(&rejoined_enrollment, "reviewer", 3))
        .await?;
    let advertised = operator.activity(&setup, &host).await?;
    assert_eq!(advertised.agents.len(), 1);
    let agent = &advertised.agents[0];
    assert_eq!(agent.availability.as_deref(), Some("ready"));
    assert_eq!(agent.delivery_capability.as_deref(), Some("private_role_worker"));
    assert_eq!(agent.private_role_id.as_deref(), Some("reviewer"));
    assert_eq!(agent.private_max_budget, Some(3));
    assert!(agent.condition.is_none());

    remy.heartbeat(&peer::HeartbeatRequest {
        attachment_ref: rejoined_enrollment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE.into()),
        ..Default::default()
    })
    .await?;
    let switched = operator.activity(&setup, &host).await?;
    assert_eq!(switched.agents.len(), 1);
    assert_eq!(
        switched.agents[0].delivery_capability.as_deref(),
        Some("autonomous_idle_wake")
    );
    without_private_role(&switched.agents[0]);

    remy.heartbeat(&ready_private_role(&rejoined_enrollment, "reviewer", 3))
        .await?;
    remy.detach(&peer::DetachRequest {
        attachment_ref: rejoined_enrollment.attachment.attachment_ref.clone(),
    })
    .await?;
    let detached = operator.activity(&setup, &host).await?;
    assert_eq!(detached.agents.len(), 1);
    assert_eq!(detached.agents[0].availability.as_deref(), Some("offline"));
    assert_eq!(detached.agents[0].expires_at_ms, Some(0));
    assert!(detached.agents[0].condition.is_none());
    assert!(detached.agents[0].delivery_capability.is_none());
    without_private_role(&detached.agents[0]);

    let lease_enrollment = remy.enroll(&enrollment("remy", "three")).await?;
    remy.heartbeat(&ready_private_role(&lease_enrollment, "reviewer", 3))
        .await?;
    let leased = operator.activity(&setup, &host).await?;
    assert_eq!(leased.agents[0].private_role_id.as_deref(), Some("reviewer"));
    assert_eq!(leased.agents[0].private_max_budget, Some(3));
    // Let the connection disappear without an explicit detach. Replaying the
    // last attached event after host replacement cannot renew a lease.
    drop(remy);
    let expiry = leased.agents[0]
        .expires_at_ms
        .ok_or_else(|| anyhow::anyhow!("missing lease"))?;
    let remaining = expiry.saturating_sub(chrono::Utc::now().timestamp_millis()).max(0);
    tokio::time::sleep(std::time::Duration::from_millis(u64::try_from(remaining)? + 10)).await;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(host);
    let host = setup.host().await?;
    let expired = operator.activity(&setup, &host).await?;
    assert_eq!(expired.agents, offline.agents);
    without_private_role(&expired.agents[0]);
    setup.remove_remy().await?;
    assert!(operator.activity(&setup, &host).await?.agents.is_empty());
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    let denied = operator
        .router(&setup, &host)
        .oneshot(operator.post(ACTIVITY, query().encode_to_vec())?)
        .await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    Ok(())
}
