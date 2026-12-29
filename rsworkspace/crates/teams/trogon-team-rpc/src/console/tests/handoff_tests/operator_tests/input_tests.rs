mod packaged_tests;
use super::*;
use async_nats::jetstream::kv;
use std::num::NonZeroU32;
use trogon_peer::{CallerId, TenantId as PeerTenantId, TrustedPeerOwner};
use trogon_peer_nats::PeerRpcOperation;
use trogon_team::input::{
    AgentId, AttachmentId, CallerId as InputCallerId, InputPhase, InputScope, InputStreamId, ManagedSessionId,
    PeerMessageId, RequestId,
};
use trogon_team_nats::{SessionInputGrantPublisher, SessionInputGrantReceipt, SessionInputs, TrustedSessionInputGrant};
use trogon_team_service::TeamServiceError;

const GET: &str = "/trogonai.teams.v1alpha1.TeamInputService/GetSessionInput";
const ANSWER: &str = "/trogonai.teams.v1alpha1.TeamInputService/AnswerSessionInput";

async fn invoke(
    app: &Router,
    operator: &Operator,
    path: &str,
    body: &impl Message,
    expected: StatusCode,
) -> Result<Vec<u8>> {
    let response = app.clone().oneshot(operator.post(path, body.encode_to_vec())?).await?;
    assert_eq!(response.status(), expected, "{path}");
    if expected == StatusCode::OK {
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    Ok(to_bytes(response.into_body(), 65536).await?.to_vec())
}

async fn grant(grants: &SessionInputGrantPublisher, operator: &Operator) -> Result<SessionInputGrantReceipt> {
    let person = operator
        .proxy
        .authenticate(&operator.headers)
        .await?
        .credential()
        .claims()
        .subject_principal()?
        .principal_id()
        .as_str()
        .to_owned();
    Ok(grants
        .issue(&TrustedSessionInputGrant {
            tenant_id: "demo".into(),
            project_id: "shop".into(),
            team_id: "checkout".into(),
            agent_id: "remy".into(),
            person_id: person,
            expires_at: u64::try_from(chrono::Utc::now().timestamp_millis())? + 300_000,
        })
        .await?)
}

async fn inventory(setup: &Setup) -> Result<SessionInputGrantPublisher> {
    setup
        .js
        .create_key_value(kv::Config {
            bucket: "TEAM_INPUT_GRANTS".into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    Ok(SessionInputGrantPublisher::open(&setup.js, trogonai_proto::teams::TenantId { value: "demo".into() }).await?)
}

fn get(id: &str) -> GetSessionInputRequest {
    GetSessionInputRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(id.into()),
        ..Default::default()
    }
}

fn answer(input: &SessionInput, decision: &str) -> AnswerSessionInputRequest {
    AnswerSessionInputRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: input.handoff_id.clone(),
        request_id: input.request_id.clone(),
        expected_revision: input.revision,
        decision: Some(decision.into()),
    }
}

/// Rebuild the durable stream key for the reserved turn under the shared handoff fixtures.
fn reserved_review_stream(
    handoff_id: &str,
    request_id: &str,
    connector_id: &str,
    generation: u64,
    attempt: u32,
) -> Result<InputStreamId> {
    let pin = format!("{}.{}.{}", hex::encode(connector_id), generation, attempt);
    let attachment_id = format!("{pin}.{}.{}.{}", hex::encode("quinn"), 1u64, 1u64);
    Ok(InputStreamId::try_from(InputScope {
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: AgentId::new("remy")?,
        managed_session_id: ManagedSessionId::new("managed-remy")?,
        caller_id: InputCallerId::new("remy")?,
        attachment_id: AttachmentId::new(attachment_id)?,
        peer_message_id: PeerMessageId::new(handoff_id)?,
        request_id: RequestId::new(request_id)?,
    })?)
}

#[tokio::test]
async fn signed_person_answers_a_prepared_direct_review_choice() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let grants = inventory(&setup).await?;
    let host = setup.input_host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    let app = operator.router(&setup, &host);
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let accepted = quinn.send(&assignment(&lead, &reviewer, "session-input-1")).await?;
    let id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    host.reconcile(0).await?;
    let reference = &reviewer.attachment.attachment_ref;
    let prepare = peer::PrepareBatchRequest {
        attachment_ref: reference.clone(),
        ..Default::default()
    };
    let prepared = remy.prepare_batch(&prepare).await?;
    assert_eq!(prepared.batch.message_ids, [id]);
    let owner = TrustedPeerOwner::new(PeerTenantId::new("demo")?, CallerId::new("remy")?);
    let request = RequestSessionInputRequest {
        handoff_id: Some(id.into()),
        peer_id: reference.peer_id.clone(),
        connector_id: reference.connector_id.clone(),
        generation: reference.generation,
    }
    .encode_to_vec();
    let open = || host.worker_input(&owner, "RequestSessionInput", &request);
    assert!(matches!(open().await, Err(TeamServiceError::Denied)));
    remy.prepare_batch(&peer::PrepareBatchRequest {
        reserve_turn_for: Some(id.into()),
        ..prepare
    })
    .await?;
    assert!(matches!(
        host.worker_input(&owner, "AnswerSessionInput", &[]).await,
        Err(TeamServiceError::Denied)
    ));
    let pending = RequestSessionInputResponse::decode_from_slice(&open().await?)?.input;
    assert_eq!(pending.state.as_deref(), Some("pending"));
    assert_eq!(pending.handoff_id.as_deref(), Some(id));
    assert!(pending.choice.is_none());
    assert_eq!(
        RequestSessionInputResponse::decode_from_slice(&open().await?)?.input,
        pending
    );
    let approve = answer(&pending, "correctness");
    invoke(&app, &operator, GET, &get(id), StatusCode::FORBIDDEN).await?;
    invoke(&app, &operator, ANSWER, &approve, StatusCode::FORBIDDEN).await?;
    let receipt = grant(&grants, &operator).await?;
    let mut forged = approve.clone();
    forged.request_id = Some("stale".into());
    invoke(&app, &operator, ANSWER, &forged, StatusCode::CONFLICT).await?;
    invoke(
        &app,
        &operator,
        ANSWER,
        &answer(&pending, "arbitrary"),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let mut forged_read = get(id);
    forged_read.peer_id = reference.peer_id.clone();
    invoke(&app, &operator, GET, &forged_read, StatusCode::BAD_REQUEST).await?;
    let query = invoke(&app, &operator, GET, &get(id), StatusCode::OK).await?;
    assert_eq!(GetSessionInputResponse::decode_from_slice(&query)?.input, pending);
    let result = invoke(&app, &operator, ANSWER, &approve, StatusCode::OK).await?;
    let answered = AnswerSessionInputResponse::decode_from_slice(&result)?.input;
    assert_eq!(answered.request_id, pending.request_id);
    assert_eq!(answered.state.as_deref(), Some("answered"));
    assert_eq!(answered.choice.as_deref(), Some("correctness"));
    assert_eq!(answered.revision, Some(2));
    assert_eq!(invoke(&app, &operator, ANSWER, &approve, StatusCode::OK).await?, result);
    invoke(
        &app,
        &operator,
        ANSWER,
        &answer(&pending, "security"),
        StatusCode::CONFLICT,
    )
    .await?;
    let mut read = GetSessionInputRequest {
        peer_id: reference.peer_id.clone(),
        connector_id: reference.connector_id.clone(),
        generation: reference.generation,
        ..get(id)
    };
    let value = host
        .worker_input(&owner, "GetSessionInput", &read.encode_to_vec())
        .await?;
    assert_eq!(GetSessionInputResponse::decode_from_slice(&value)?.input, answered);
    read.generation = read.generation.map(|g| g + 1);
    assert!(matches!(
        host.worker_input(&owner, "GetSessionInput", &read.encode_to_vec())
            .await,
        Err(TeamServiceError::Denied)
    ));
    setup.roles.delete(&operator.key).await?;
    assert!(matches!(open().await, Err(TeamServiceError::Denied)));
    operator.activity(&setup, &host).await?;
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    drop(app);
    drop(host);
    let replacement = setup.input_host().await?;
    let body = invoke(
        &operator.router(&setup, &replacement),
        &operator,
        GET,
        &get(id),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(GetSessionInputResponse::decode_from_slice(&body)?.input, answered);

    // A retry under the same attachment is a different reserved turn.
    // A delayed Console POST must never answer it using a previous decision.
    let server = replacement.register(&service).await?;
    setup.js.query_account().await?;
    remy.prepare_batch(&peer::PrepareBatchRequest {
        attachment_ref: reference.clone(),
        reserve_turn_for: Some(id.into()),
        ..Default::default()
    })
    .await?;
    let fresh = replacement
        .worker_input(&owner, "RequestSessionInput", &request)
        .await?;
    let fresh = RequestSessionInputResponse::decode_from_slice(&fresh)?.input;
    assert_ne!(fresh.request_id, answered.request_id);
    assert_eq!(fresh.state.as_deref(), Some("pending"));
    let app = operator.router(&setup, &replacement);
    invoke(&app, &operator, ANSWER, &approve, StatusCode::CONFLICT).await?;
    let observed = invoke(&app, &operator, GET, &get(id), StatusCode::OK).await?;
    assert_eq!(GetSessionInputResponse::decode_from_slice(&observed)?.input, fresh);
    invoke(&app, &operator, ANSWER, &answer(&fresh, "security"), StatusCode::OK).await?;
    grants.revoke(&receipt).await?;
    assert!(matches!(
        replacement.worker_input(&owner, "RequestSessionInput", &request).await,
        Err(TeamServiceError::Denied)
    ));
    invoke(&app, &operator, GET, &get(id), StatusCode::FORBIDDEN).await?;
    invoke(&app, &operator, ANSWER, &approve, StatusCode::FORBIDDEN).await?;
    server.stop().await.map_err(|_| anyhow::anyhow!("stop replacement"))?;
    Ok(())
}

#[tokio::test]
async fn authenticated_detach_withdraws_pending_signed_review_for_exact_attachment() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let grants = inventory(&setup).await?;
    let host = setup.input_host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    let app = operator.router(&setup, &host);
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let accepted = quinn
        .send(&assignment(&lead, &reviewer, "session-input-detach-1"))
        .await?;
    let id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    host.reconcile(0).await?;
    let reference = &reviewer.attachment.attachment_ref;
    let prepare = peer::PrepareBatchRequest {
        attachment_ref: reference.clone(),
        ..Default::default()
    };
    let prepared = remy.prepare_batch(&prepare).await?;
    assert_eq!(prepared.batch.message_ids, [id]);
    let reserved = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            reserve_turn_for: Some(id.into()),
            ..prepare
        })
        .await?;
    let attempt = reserved
        .reserved_turn_attempt
        .ok_or_else(|| anyhow::anyhow!("reserved turn attempt"))?;
    let owner = TrustedPeerOwner::new(PeerTenantId::new("demo")?, CallerId::new("remy")?);
    let request = RequestSessionInputRequest {
        handoff_id: Some(id.into()),
        peer_id: reference.peer_id.clone(),
        connector_id: reference.connector_id.clone(),
        generation: reference.generation,
    }
    .encode_to_vec();
    let pending = RequestSessionInputResponse::decode_from_slice(
        &host.worker_input(&owner, "RequestSessionInput", &request).await?,
    )?
    .input;
    assert_eq!(pending.state.as_deref(), Some("pending"));
    let request_id = pending
        .request_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("request id"))?;
    let connector_id = reference
        .connector_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("connector"))?;
    let generation = reference.generation.ok_or_else(|| anyhow::anyhow!("generation"))?;
    let stream = reserved_review_stream(id, request_id, connector_id, generation, attempt)?;
    let capacity = NonZeroU32::new(16_777_216).ok_or_else(|| anyhow::anyhow!("capacity"))?;
    let history = SessionInputs::open(setup.js.clone(), "demo", capacity).await?;
    assert!(matches!(
        history.read(&stream).await?.phase(),
        InputPhase::Pending { .. }
    ));
    grant(&grants, &operator).await?;

    let detach = peer::DetachRequest {
        attachment_ref: reference.clone(),
    };
    let stranger = TrustedPeerOwner::new(PeerTenantId::new("demo")?, CallerId::new("quinn")?);
    assert!(
        PeerRpcOperation::<peer::DetachRequest>::execute(host.as_ref(), &stranger, detach.clone())
            .await
            .is_err(),
        "wrong owner must not detach"
    );
    assert!(matches!(
        history.read(&stream).await?.phase(),
        InputPhase::Pending { .. }
    ));

    let stale = peer::DetachRequest {
        attachment_ref: peer::AttachmentRef {
            generation: Some(generation + 1),
            ..reference
                .as_option()
                .ok_or_else(|| anyhow::anyhow!("reference"))?
                .clone()
        }
        .into(),
    };
    assert!(
        PeerRpcOperation::<peer::DetachRequest>::execute(host.as_ref(), &owner, stale)
            .await
            .is_err(),
        "wrong generation must not detach"
    );
    assert!(matches!(
        history.read(&stream).await?.phase(),
        InputPhase::Pending { .. }
    ));

    PeerRpcOperation::<peer::DetachRequest>::execute(host.as_ref(), &owner, detach.clone())
        .await
        .map_err(|_| anyhow::anyhow!("exact detach failed"))?;
    assert!(matches!(
        history.read(&stream).await?.phase(),
        InputPhase::Withdrawn { .. }
    ));
    PeerRpcOperation::<peer::DetachRequest>::execute(host.as_ref(), &owner, detach)
        .await
        .map_err(|_| anyhow::anyhow!("idempotent detach failed"))?;
    assert!(matches!(
        history.read(&stream).await?.phase(),
        InputPhase::Withdrawn { .. }
    ));

    invoke(
        &app,
        &operator,
        ANSWER,
        &answer(&pending, "correctness"),
        StatusCode::FORBIDDEN,
    )
    .await?;
    assert!(matches!(
        host.worker_input(
            &owner,
            "GetSessionInput",
            &GetSessionInputRequest {
                peer_id: reference.peer_id.clone(),
                connector_id: reference.connector_id.clone(),
                generation: reference.generation,
                ..get(id)
            }
            .encode_to_vec()
        )
        .await,
        Err(TeamServiceError::Denied)
    ));

    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    drop(app);
    drop(host);
    let reopened = SessionInputs::open(setup.js.clone(), "demo", capacity).await?;
    assert!(matches!(
        reopened.read(&stream).await?.phase(),
        InputPhase::Withdrawn { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn authenticated_detach_ignores_reserved_reply_ineligible_for_signed_input() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    inventory(&setup).await?;
    let host = setup.input_host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let accepted = quinn
        .send(&assignment(&lead, &reviewer, "session-input-detach-reply-1"))
        .await?;
    let handoff_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    host.reconcile(0).await?;
    let review = peer::PrepareBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        ..Default::default()
    };
    let prepared_review = remy.prepare_batch(&review).await?;
    assert_eq!(prepared_review.batch.message_ids, [handoff_id]);
    remy.prepare_batch(&peer::PrepareBatchRequest {
        reserve_turn_for: Some(handoff_id.into()),
        ..review
    })
    .await?;
    let mut reply = assignment(&reviewer, &lead, &format!("managed-reply-{handoff_id}"));
    reply.reply_to_message_id = Some(handoff_id.to_owned());
    reply.text = Some("Correlated reply is not a signed review".into());
    let answered = remy.send(&reply).await?;
    let reply_id = answered
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("reply"))?;
    host.reconcile(1).await?;

    let prepared = quinn
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            ..Default::default()
        })
        .await?;
    assert_eq!(prepared.batch.message_ids, [reply_id]);
    quinn
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            reserve_turn_for: Some(reply_id.into()),
            ..Default::default()
        })
        .await?;

    let owner = TrustedPeerOwner::new(PeerTenantId::new("demo")?, CallerId::new("quinn")?);
    let reference = &lead.attachment.attachment_ref;
    assert!(matches!(
        host.worker_input(
            &owner,
            "RequestSessionInput",
            &RequestSessionInputRequest {
                handoff_id: Some(reply_id.into()),
                peer_id: reference.peer_id.clone(),
                connector_id: reference.connector_id.clone(),
                generation: reference.generation,
            }
            .encode_to_vec()
        )
        .await,
        Err(TeamServiceError::Denied)
    ));

    let detach = peer::DetachRequest {
        attachment_ref: reference.clone(),
    };
    PeerRpcOperation::<peer::DetachRequest>::execute(host.as_ref(), &owner, detach.clone())
        .await
        .map_err(|_| anyhow::anyhow!("detach with reserved reply failed"))?;
    PeerRpcOperation::<peer::DetachRequest>::execute(host.as_ref(), &owner, detach)
        .await
        .map_err(|_| anyhow::anyhow!("idempotent detach with reserved reply failed"))?;

    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
