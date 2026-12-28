//! Standing-policy reclaim after a packaged run-role crash mid-turn.
//! Shares helpers with the parent standing-assignment scenarios.

use super::*;

async fn progress(broker: &Broker, id: &str, expected: &str, attempts: u32) -> Result<()> {
    let mut sender = broker.peer_process("quinn")?.context("missing sender")?;
    sender.args(["status", "--request-id", "role-worker-reclaim-1"]);
    let receipt = super::super::super::packaged_tests::invoke(sender, None).await?;
    without_private(receipt.as_bytes());
    let value = serde_json::from_str::<serde_json::Value>(&receipt)?;
    assert_eq!(value["message_id"], id);
    assert_eq!(value["work_status"], expected);
    assert_eq!(value["reserved_turns"], attempts);
    assert_eq!(value["turn_limit"], 3);
    assert_eq!(value.as_object().map(|row| row.len()), Some(5));
    Ok(())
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

async fn wait_until_ms(deadline_ms: u64) -> Result<()> {
    let now = u64::try_from(chrono::Utc::now().timestamp_millis())?;
    let remaining = deadline_ms.saturating_sub(now);
    ensure!(
        (0..=15_000).contains(&remaining),
        "unexpected lease remaining={remaining}"
    );
    tokio::time::sleep(Duration::from_millis(remaining + 50)).await;
    Ok(())
}

#[tokio::test]
async fn packaged_worker_reclaims_standing_assignment_after_crash_over_tls() -> Result<()> {
    let broker = Broker::private_reviewer().await?;
    let Some(_) = broker.peer_process("remy")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::with_callers(
        jetstream::new(service.clone()),
        &[("quinn", "quinn"), ("remy", "review-agent")],
    )
    .await?;
    let host = setup.work_host_options(false, true).await?;
    super::super::automatic_offer_tests::allow_review(&setup, "review-agent").await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    setup.grant("review-agent").await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;

    let generic = generic_offer();
    let posted_generic = send(&app, &operator, WORK, "OfferWork", &generic, StatusCode::OK).await?;
    without_private(&posted_generic);

    let reclaim = async {
        let mut sender = broker
            .peer_process("quinn")?
            .ok_or_else(|| anyhow::anyhow!("missing sender"))?;
        sender.args([
            "send",
            "--role",
            "reviewer",
            "--budget",
            "3",
            "--require-capability",
            "verify",
            "--request-id",
            "role-worker-reclaim-1",
        ]);
        let request_id = super::super::super::packaged_tests::invoke(sender, Some(PRIVATE)).await?;
        assert!(!request_id.is_empty());
        let task_id = crate::handoff::automatic_task_id(&request_id);

        host.reconcile(0).await?;
        progress(&broker, &request_id, "offered", 0).await?;
        let offered = send(
            &app,
            &operator,
            WORK,
            "GetWork",
            &get(Some(task_id.clone())),
            StatusCode::OK,
        )
        .await?;
        without_private(&offered);
        let offered = GetWorkResponse::decode_from_slice(&offered)?;
        assert_eq!(offered.work.status.as_deref(), Some("offered"));
        assert!(offered.work.holder_id.is_none());
        assert_eq!(offered.work.correlation_id.as_deref(), Some(request_id.as_str()));

        remy.detach(&peer::DetachRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
        })
        .await?;

        // Short grant so the first claim lease expires without waiting an hour.
        setup.set_grant("review-agent", &["verify"], 3, 8_000).await?;

        let mut process = broker
            .peer_process("remy")?
            .ok_or_else(|| anyhow::anyhow!("missing packaged team-peer"))?;
        process.args(role_args());
        let sandbox = agent::interrupt_worker(broker.service().await?, &mut process, &request_id).await?;

        progress(&broker, &request_id, "claimed", 1).await?;
        let held_body = send(
            &app,
            &operator,
            WORK,
            "GetWork",
            &get(Some(task_id.clone())),
            StatusCode::OK,
        )
        .await?;
        without_private(&held_body);
        let first = GetWorkResponse::decode_from_slice(&held_body)?;
        assert_eq!(first.work.status.as_deref(), Some("claimed"));
        assert_eq!(first.work.holder_id.as_deref(), Some("review-agent"));
        assert_eq!(first.work.fencing_token, Some(1));
        assert_eq!(first.work.correlation_id.as_deref(), Some(request_id.as_str()));
        let first_fence = first
            .work
            .fencing_token
            .ok_or_else(|| anyhow::anyhow!("missing first fence"))?;
        let first_revision = first
            .work
            .revision
            .ok_or_else(|| anyhow::anyhow!("missing first revision"))?;
        let claim_expires = first
            .work
            .claim_expires_at_ms
            .ok_or_else(|| anyhow::anyhow!("missing claim lease"))?;
        let presence = operator.activity(&setup, &host).await?;
        let peer_expires = presence
            .agents
            .iter()
            .find(|agent| agent.agent_id.as_deref() == Some("review-agent"))
            .and_then(|agent| agent.expires_at_ms)
            .and_then(|ms| u64::try_from(ms).ok())
            .context("missing worker lease")?;
        let now = u64::try_from(chrono::Utc::now().timestamp_millis())?;
        ensure!(
            claim_expires > now && peer_expires > now,
            "worker was not interrupted during live leases"
        );
        assert_eq!(presence.entries.len(), 1);
        assert_eq!(presence.entries[0].status.as_deref(), Some("prepared"));
        assert_eq!(presence.entries[0].automatic_work_status.as_deref(), Some("claimed"));
        wait_until_ms(claim_expires.max(peer_expires)).await?;
        progress(&broker, &request_id, "lease_expired", 1).await?;

        let expired = operator.activity(&setup, &host).await?;
        assert_eq!(
            expired.entries[0].automatic_work_status.as_deref(),
            Some("lease_expired")
        );
        setup.grant("review-agent").await?;
        let (ready, claimed) = tokio::sync::oneshot::channel();
        let reviewed = agent::review_prompt(
            broker.service().await?,
            Some(agent::EffectRetry {
                message_id: request_id.clone(),
                sandbox,
            }),
            Some(ready),
        )
        .await?;
        let check_fence = async {
            let resume = claimed.await?;
            let remy_work = broker.work("remy").await?;
            let current = remy_work.get_work(&get(Some(task_id.clone()))).await?.work;
            assert_eq!(current.status.as_deref(), Some("claimed"));
            assert_eq!(current.fencing_token, Some(first_fence + 1));
            assert_eq!(current.revision, Some(first_revision + 1));
            progress(&broker, &request_id, "claimed", 2).await?;
            for expected_revision in [first.work.revision, current.revision] {
                let late = CompleteWorkRequest {
                    project_id: setup::project().into(),
                    team_id: setup::team().into(),
                    task_id: Some(task_id.clone()),
                    expected_revision,
                    fencing_token: Some(first_fence),
                    result_id: Some("late-first".into()),
                    correlation_id: Some(request_id.clone()),
                    evidence_ref: Some("late-output".into()),
                };
                assert!(
                    matches!(
                        remy_work.complete_work(&late).await,
                        Err(trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)))
                            if fault.code().code() == trogonai_proto::google::rpc::Code::ABORTED
                    ),
                    "expected stale claim conflict"
                );
            }
            resume.send(()).map_err(|_| anyhow::anyhow!("replacement disconnected"))
        };
        let (reply, (), ()) = tokio::try_join!(async { reviewed.await? }, silent(process), check_fence)?;
        ensure!(!reply.trim().is_empty(), "missing managed reply text");
        progress(&broker, &request_id, "completed", 2).await?;

        let body = send(
            &app,
            &operator,
            WORK,
            "GetWork",
            &get(Some(task_id.clone())),
            StatusCode::OK,
        )
        .await?;
        without_private(&body);
        assert!(!body.windows(reply.len()).any(|part| part == reply.as_bytes()));
        let read = GetWorkResponse::decode_from_slice(&body)?;
        assert_eq!(read.work.status.as_deref(), Some("completed"));
        assert_eq!(read.work.holder_id.as_deref(), Some("review-agent"));
        assert!(
            read.work.fencing_token.is_some_and(|token| token > first_fence),
            "replacement must raise the fencing token"
        );
        assert_eq!(read.work.result_correlation_id.as_deref(), Some(request_id.as_str()));
        let reply_id = read
            .work
            .result_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing result id"))?;
        assert_eq!(read.work.result_evidence_ref.as_deref(), Some(reply_id));
        assert_ne!(reply_id, request_id);

        let actors = setup.task_actors(&task_id).await?;
        assert_eq!(actors.len(), 4);
        assert_eq!(actors.first(), Some(&("service".into(), "team-private-offers".into())));
        assert_eq!(actors.iter().filter(|(kind, _)| kind == "service").count(), 1);
        assert!(
            actors
                .iter()
                .skip(1)
                .all(|(kind, id)| kind == "agent" && id == "review-agent")
        );

        let generic_body = send(
            &app,
            &operator,
            WORK,
            "GetWork",
            &get(generic.task_id.clone()),
            StatusCode::OK,
        )
        .await?;
        without_private(&generic_body);
        let still_open = GetWorkResponse::decode_from_slice(&generic_body)?;
        assert_eq!(still_open.work.status.as_deref(), Some("offered"));
        assert!(still_open.work.holder_id.is_none());

        let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
        let replies = receive(&quinn, &lead).await?;
        assert_eq!(replies.messages.len(), 1);
        assert_eq!(
            replies.messages[0].metadata.reply_to_message_id.as_deref(),
            Some(request_id.as_str())
        );
        assert_eq!(replies.messages[0].metadata.message_id.as_deref(), Some(reply_id));
        ensure!(
            replies.messages[0].text.as_deref() == Some(reply.as_str()),
            "private reply mismatch"
        );
        ensure!(
            receive(&quinn, &lead).await? == replies,
            "different private batch on retry"
        );
        quinn
            .acknowledge_batch(&peer::AcknowledgeBatchRequest {
                attachment_ref: lead.attachment.attachment_ref.clone(),
                batch_id: replies.batch.batch_id.clone(),
            })
            .await?;

        let activity = operator.activity(&setup, &host).await?;
        let wire = activity.encode_to_vec();
        without_private(&wire);
        assert!(!wire.windows(reply.len()).any(|part| part == reply.as_bytes()));
        assert!(activity.entries.iter().any(|entry| {
            entry.handoff_id.as_deref() == Some(request_id.as_str())
                && entry.automatic_task_id.as_deref() == Some(task_id.as_str())
                && entry.automatic_work_status.as_deref() == Some("completed")
                && entry.sender_agent_id.as_deref() == Some("quinn")
                && entry.recipient_agent_id.as_deref() == Some("review-agent")
                && entry.status.as_deref() == Some("acknowledged")
        }));
        assert_eq!(
            activity
                .entries
                .iter()
                .filter(|entry| {
                    !entry.requested_work.is_set()
                        && entry.automatic_task_id.is_none()
                        && entry.automatic_work_status.is_none()
                        && entry.reply_to.as_deref() == Some(request_id.as_str())
                        && entry.sender_agent_id.as_deref() == Some("review-agent")
                        && entry.recipient_agent_id.as_deref() == Some("quinn")
                        && entry.status.as_deref() == Some("acknowledged")
                })
                .count(),
            1
        );
        Ok::<_, anyhow::Error>(())
    };

    tokio::select! {
        _=host.run()=>anyhow::bail!("host stopped"),
        result=timeout(Duration::from_secs(130), reclaim)=>result??,
    };

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
