use super::*;

fn missing(error: trogon_peer_nats::PeerRpcClientError) -> bool {
    matches!(
        error,
        trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if fault.code().code() == trogonai_proto::google::rpc::Code::FAILED_PRECONDITION
    )
}

pub(super) fn status_key(attachment: &peer::EnrollResponse, key: &str) -> peer::StatusRequest {
    peer::StatusRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        idempotency_key: Some(key.into()),
    }
}

pub(super) fn private_request(lead: &peer::EnrollResponse, key: &str) -> peer::SendRequest {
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

pub(super) fn ready(attachment: &peer::EnrollResponse) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
        private_role_id: Some("reviewer".into()),
        private_max_budget: Some(3),
        ..Default::default()
    }
}

fn without_private(status: &peer::StatusResponse) {
    assert!(
        !status
            .encode_to_vec()
            .windows(PRIVATE.len())
            .any(|part| part == PRIVATE.as_bytes())
    );
}

pub(super) fn assert_work(status: &peer::StatusResponse, expected: Option<peer::PrivateWorkStatus>) {
    assert_eq!(status.work_status.and_then(|value| value.as_known()), expected);
    without_private(status);
    assert!(status.message.is_set());
    assert!(status.queued_until_ms.is_none());
    assert!(!status.request_batch.is_set());
    assert!(status.observed_at.is_set());
    assert!(status.status.and_then(|value| value.as_known()).is_some_and(|status| {
        matches!(
            status,
            peer::MessageStatus::MESSAGE_STATUS_ACCEPTED
                | peer::MessageStatus::MESSAGE_STATUS_INTAKE_RECORDED
                | peer::MessageStatus::MESSAGE_STATUS_BATCH_PREPARED
                | peer::MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED
        )
    }));
}

pub(super) async fn standing_members(
    broker: &Broker,
    setup: &Setup,
) -> Result<(
    trogon_peer_nats::PeerRpcClient,
    trogon_peer_nats::PeerRpcClient,
    peer::EnrollResponse,
    peer::EnrollResponse,
)> {
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    setup.grant("remy").await?;
    allow_review(setup, "remy").await?;
    remy.heartbeat(&ready(&reviewer)).await?;
    Ok((quinn, remy, lead, reviewer))
}

#[tokio::test]
async fn standing_policy_sender_status_reports_claim_and_cancellation_over_tls() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host_options(false, true).await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;

    let (quinn, remy, lead, reviewer) = standing_members(&broker, &setup).await?;
    let key = "work-progress-cancel";
    let accepted = quinn.send(&private_request(&lead, key)).await?;
    let request_id = accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing private request id"))?;
    host.reconcile(0).await?;
    let task = crate::handoff::automatic_task_id(&request_id);
    assert_eq!(
        setup.task_actors(&task).await?,
        [("service".into(), "team-private-offers".into())]
    );

    let offered = quinn.status(&status_key(&lead, key)).await?;
    assert_eq!(offered.message.message_id.as_deref(), Some(request_id.as_str()));
    assert_work(&offered, Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_OFFERED));
    assert!(remy.status(&status_key(&lead, key)).await.is_err_and(denied));

    let remy_work = broker.work("remy").await?;
    let claimed = trogon_team_rpc::wait_for_private_role(
        &remy_work,
        &remy,
        &reviewer.attachment.attachment_ref,
        trogon_team_rpc::PrivateRole {
            project: setup::project(),
            team: setup::team(),
            role: "reviewer".into(),
            maximum_budget: std::num::NonZeroU64::new(3).ok_or_else(|| anyhow::anyhow!("budget"))?,
            wait: Duration::from_secs(5),
        },
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("missing private claim"))?;
    assert_eq!(claimed.task.task_id.as_deref(), Some(task.as_str()));
    assert_work(
        &quinn.status(&status_key(&lead, key)).await?,
        Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_CLAIMED),
    );
    assert!(remy.status(&status_key(&reviewer, key)).await.is_err_and(missing));

    let app = operator.router(&setup, &host);
    let cancel = CancelWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: Some(task),
        expected_revision: Some(claimed.revision.get()),
        fencing_token: Some(claimed.fencing_token.get()),
    };
    let body = send(&app, &operator, WORK, "CancelWork", &cancel, StatusCode::OK).await?;
    let stopped = CancelWorkResponse::decode_from_slice(&body)?;
    assert_eq!(stopped.work.status.as_deref(), Some("cancelled"));

    let activity = operator.activity(&setup, &host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].automatic_work_status.as_deref(), Some("cancelled"));
    assert_ne!(activity.entries[0].status.as_deref(), Some("cancelled"));

    let cancelled = quinn.status(&status_key(&lead, key)).await?;
    assert_work(&cancelled, Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_CANCELLED));
    assert!(remy.status(&status_key(&lead, key)).await.is_err_and(denied));

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
