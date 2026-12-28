use super::super::fail_one_turn;
use super::work_tests::read_role_grant;
use super::{
    Broker, CONTROL, ControlHandoffRequest, ControlHandoffResponse, GetHandoffHistoryRequest,
    GetHandoffHistoryResponse, HISTORY, Message, Operator, ProjectRole, Result, ServiceExt, Setup, StatusCode,
    assignment, enrollment, header, jetstream, membership_key_for, setup, to_bytes,
};
use crate::console::constants::WORK;
use anyhow::Context as _;
use trogonai_proto::peers::v1alpha1 as peer;
use trogonai_proto::teams::{OfferPrivateWorkRequest, OfferWorkRequest};

fn status_key(attachment: &peer::EnrollResponse, key: &str) -> peer::StatusRequest {
    peer::StatusRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        idempotency_key: Some(key.into()),
    }
}

#[tokio::test]
async fn signed_admin_retires_exhausted_direct_handoff_after_detach_with_fifo_after_restart() -> Result<()> {
    exercise_retirement(false).await
}

#[tokio::test]
async fn a_manual_offer_blocks_even_a_previously_displayed_retirement() -> Result<()> {
    exercise_retirement(true).await
}

async fn exercise_retirement(offer_before_confirmation: bool) -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = if offer_before_confirmation {
        setup.work_host().await?
    } else {
        let ceilings = trogon_team_nats::WorkCeilings {
            team_units: 10,
            team_claims: 3,
            cumulative_units: 100,
            delegations_per_agent: 1,
        };
        let deadline = u64::try_from(chrono::Utc::now().timestamp_millis() + 600_000)?;
        setup
            .provision_work_limits()
            .await?
            .publish_with_handoff_limit("checkout", ceilings, 10, 1, deadline, 0)
            .await?;
        let host = setup.handoff_host().await?;
        setup.grant("remy").await?;
        host
    };
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let first_generation = reviewer.attachment.attachment_ref.generation;
    let accepted = quinn.send(&assignment(&lead, &reviewer, "retire-1")).await?;
    let handoff_id = accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    host.reconcile(0).await?;

    fail_one_turn(&remy, &reviewer.attachment.attachment_ref, &handoff_id).await?;
    let remy = broker.rpc("remy").await?;
    let reconnect = remy.enroll(&enrollment("remy", "one")).await?;
    assert_eq!(reconnect.peer_id, reviewer.peer_id);
    assert_eq!(reconnect.attachment.attachment_ref.generation, first_generation);
    fail_one_turn(&remy, &reconnect.attachment.attachment_ref, &handoff_id).await?;
    let remy = broker.rpc("remy").await?;
    let still = remy.enroll(&enrollment("remy", "one")).await?;
    assert_eq!(still.attachment.attachment_ref.generation, first_generation);
    fail_one_turn(&remy, &still.attachment.attachment_ref, &handoff_id).await?;

    let exhausted = operator.activity(&setup, &host).await?;
    assert_eq!(exhausted.entries.len(), 1);
    assert_eq!(exhausted.entries[0].handoff_id.as_deref(), Some(handoff_id.as_str()));
    assert_eq!(exhausted.entries[0].reserved_turns, Some(3));
    assert_eq!(exhausted.entries[0].turn_limit, Some(3));
    assert_eq!(exhausted.entries[0].status.as_deref(), Some("turns_exhausted"));
    assert_eq!(exhausted.entries[0].revision, Some(1));

    let app = operator.router(&setup, &host);
    let reason = "Release blocked inbox after Session stop";
    let request_id = "operator-retire-1";
    let retire = |revision, request: &str| ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(handoff_id.clone()),
        expected_revision: Some(revision),
        action: Some("retire".into()),
        reason: Some(reason.into()),
        request_id: Some(request.into()),
    };
    let retire_body = retire(1, request_id).encode_to_vec();
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, retire_body.clone())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );

    remy.detach(&peer::DetachRequest {
        attachment_ref: still.attachment.attachment_ref.clone(),
    })
    .await?;

    let ready = operator.activity(&setup, &host).await?;
    assert_eq!(ready.entries.len(), 1);
    assert_eq!(ready.entries[0].handoff_id.as_deref(), Some(handoff_id.as_str()));
    assert_eq!(ready.entries[0].status.as_deref(), Some("retirement_ready"));
    assert_eq!(ready.entries[0].reserved_turns, Some(3));
    assert_eq!(ready.entries[0].turn_limit, Some(3));
    assert_eq!(ready.entries[0].revision, Some(1));
    assert!(ready.entries[0].reply_to.is_none());
    assert!(!ready.entries[0].requested_work.is_set());
    assert!(ready.entries[0].automatic_work_status.is_none());

    if offer_before_confirmation {
        let offer = OfferPrivateWorkRequest {
            offer: OfferWorkRequest {
                project_id: setup::project().into(),
                team_id: setup::team().into(),
                task_id: Some("task-retire".into()),
                offer_id: Some("offer-retire".into()),
                role_id: Some("reviewer".into()),
                correlation_id: Some(handoff_id.clone()),
                evidence_ref: Some("input-1".into()),
                required_capabilities: vec!["verify".into()],
                budget: Some(3),
            }
            .into(),
            recipient_agent_id: Some("remy".into()),
        };
        let path = format!("{WORK}OfferPrivateWork");
        assert_eq!(
            app.clone()
                .oneshot(operator.post(&path, offer.encode_to_vec())?)
                .await?
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            app.oneshot(operator.post(CONTROL, retire_body)?).await?.status(),
            StatusCode::CONFLICT
        );
        let blocked = operator.activity(&setup, &host).await?;
        assert_eq!(blocked.entries[0].status.as_deref(), Some("turns_exhausted"));
        assert_eq!(blocked.entries[0].revision, Some(1));
        server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
        return Ok(());
    }

    let detached = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(detached.work_usage.active_handoffs, Some(1));
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, retire_body.clone())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;

    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(operator.post(CONTROL, retire_body.clone())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 65536).await?;
        let updated = ControlHandoffResponse::decode_from_slice(&bytes)?;
        assert_eq!(updated.entry.handoff_id.as_deref(), Some(handoff_id.as_str()));
        assert_eq!(updated.entry.revision, Some(2));
        assert_eq!(updated.entry.status.as_deref(), Some("retired"));
        assert_ne!(updated.entry.status.as_deref(), Some("acknowledged"));
        assert_ne!(updated.entry.status.as_deref(), Some("cancelled"));
    }
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, retire(2, "operator-retire-conflict").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, retire(1, "operator-retire-stale").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );

    let mut changed = retire(1, request_id);
    changed.reason = Some("Different decision".into());
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, changed.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );

    let history = GetHandoffHistoryRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(handoff_id.clone()),
        before_revision: None,
    };
    let response = app
        .clone()
        .oneshot(operator.post(HISTORY, history.encode_to_vec())?)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let page = GetHandoffHistoryResponse::decode_from_slice(&to_bytes(response.into_body(), 65536).await?)?;
    assert_eq!(page.decisions.len(), 1);
    assert_eq!(page.decisions[0].revision, Some(2));
    assert_eq!(page.decisions[0].action.as_deref(), Some("retire"));
    assert_eq!(page.decisions[0].reason.as_deref(), Some(reason));
    assert_eq!(
        &membership_key_for(
            "shop",
            page.decisions[0]
                .actor_id
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("missing decision actor"))?
        ),
        &operator.key
    );
    assert!(page.decisions[0].timestamp_ms.is_some_and(|value| value > 0));

    let released = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(released.work_usage.active_handoffs, Some(0));
    let retired = operator.activity(&setup, &host).await?;
    assert_eq!(retired.entries.len(), 1);
    assert_eq!(retired.entries[0].status.as_deref(), Some("retired"));
    assert_eq!(retired.entries[0].revision, Some(2));
    assert_ne!(retired.entries[0].status.as_deref(), Some("acknowledged"));
    assert_eq!(
        retired
            .entries
            .iter()
            .filter(|entry| entry.reply_to.as_deref() == Some(handoff_id.as_str()))
            .count(),
        0
    );

    drop(remy);
    drop(quinn);
    drop(app);
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.handoff_host().await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let restarted = remy.enroll(&enrollment("remy", "two")).await?;
    assert_eq!(restarted.peer_id, reviewer.peer_id);
    assert_ne!(restarted.attachment.attachment_ref.generation, first_generation);

    let sender = quinn.status(&status_key(&lead, "retire-1")).await?;
    assert_eq!(
        sender.status.and_then(|value| value.as_known()),
        Some(peer::MessageStatus::MESSAGE_STATUS_CANCELLED)
    );
    assert_eq!(sender.message.message_id.as_deref(), Some(handoff_id.as_str()));
    assert_ne!(
        sender.status.and_then(|value| value.as_known()),
        Some(peer::MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED)
    );

    let activity = operator.activity(&setup, &host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].handoff_id.as_deref(), Some(handoff_id.as_str()));
    assert_eq!(activity.entries[0].status.as_deref(), Some("retired"));
    assert_ne!(activity.entries[0].status.as_deref(), Some("acknowledged"));

    let mut late_reply = assignment(&restarted, &lead, "late-reply");
    late_reply.reply_to_message_id = Some(handoff_id.clone());
    let Err(refused) = remy.send(&late_reply).await else {
        anyhow::bail!("a retired request accepted a late reply");
    };
    assert!(super::super::denied(refused));
    assert_eq!((sender.reserved_turns, sender.turn_limit), (Some(3), Some(3)));
    assert!(sender.managed_reply_id.is_none());

    // Operator inspection can outlast an attachment lease on a busy broker.
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let restarted = remy.enroll(&enrollment("remy", "two")).await?;
    let next = quinn
        .send(&assignment(&lead, &restarted, "retire-2"))
        .await
        .context("send after retirement")?;
    host.reconcile(0).await?;
    let delivered = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: restarted.attachment.attachment_ref.clone(),
            prompt_id: Some("after-retirement".into()),
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .context("prepare after retirement")?;
    assert!(delivered.batch.is_set());
    assert_eq!(delivered.messages.len(), 1);
    assert_eq!(delivered.messages[0].metadata, next.message);
    assert_eq!(
        delivered.batch.message_ids,
        [next.message.message_id.as_deref().unwrap_or_default()]
    );
    assert_ne!(delivered.batch.message_ids, [handoff_id.as_str()]);
    let reserved = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: restarted.attachment.attachment_ref.clone(),
            reserve_turn_for: next.message.message_id.clone(),
            ..Default::default()
        })
        .await
        .context("reserve after retirement")?;
    assert_eq!(reserved.reserved_turn_attempt, Some(1));

    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
