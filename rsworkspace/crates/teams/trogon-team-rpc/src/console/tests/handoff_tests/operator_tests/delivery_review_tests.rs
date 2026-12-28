use super::*;
use trogonai_proto::peers::v1alpha1 as peer;

#[tokio::test]
async fn signed_admins_require_a_second_reviewer_before_delivery_and_lose_access_on_revocation() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let (requester, approver) = Operator::pair().await?;
    assert_ne!(requester.key, approver.key);

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let prepare = peer::PrepareBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        prompt_id: None,
        expected_request_id: None,
        reserve_turn_for: None,
    };
    let app = requester.router(&setup, &host);
    let query = query();
    for admin in [&requester, &approver] {
        setup
            .roles
            .put(&admin.key, ProjectRole::Administrator.as_str().into())
            .await?;
    }

    let cancelled = quinn
        .send(&assignment(&lead, &reviewer, "delivery-review-cancel"))
        .await?;
    let cancelled_id = cancelled
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing cancelled handoff"))?;
    let cancel_control = |revision, action: &str| ControlHandoffRequest {
        project_id: query.project_id.clone(),
        team_id: query.team_id.clone(),
        handoff_id: Some(cancelled_id.clone()),
        expected_revision: Some(revision),
        action: Some(action.to_owned()),
        reason: Some("Second administrator delivery review".into()),
        request_id: Some(format!("cancel-{action}-{revision}")),
    };
    assert_eq!(
        app.clone()
            .oneshot(requester.post(CONTROL, cancel_control(1, "pause").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::OK
    );
    let awaiting = app
        .clone()
        .oneshot(requester.post(CONTROL, cancel_control(2, "request_review").encode_to_vec())?)
        .await?;
    assert_eq!(awaiting.status(), StatusCode::OK);
    assert_eq!(
        ControlHandoffResponse::decode_from_slice(&to_bytes(awaiting.into_body(), 65536).await?)?
            .entry
            .status
            .as_deref(),
        Some("awaiting_review")
    );
    assert_eq!(
        app.clone()
            .oneshot(requester.post(CONTROL, cancel_control(3, "resume").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.clone()
            .oneshot(approver.post(CONTROL, cancel_control(3, "cancel").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::OK
    );
    host.reconcile(0).await?;
    assert!(!remy.prepare_batch(&prepare).await?.batch.is_set());

    let accepted = quinn
        .send(&assignment(&lead, &reviewer, "delivery-review-approve"))
        .await?;
    let handoff = accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing handoff id"))?;
    let history = |before_revision| GetHandoffHistoryRequest {
        project_id: query.project_id.clone(),
        team_id: query.team_id.clone(),
        handoff_id: Some(handoff.clone()),
        before_revision,
    };
    let control = |revision, action: &str, tag: &str| ControlHandoffRequest {
        project_id: query.project_id.clone(),
        team_id: query.team_id.clone(),
        handoff_id: Some(handoff.clone()),
        expected_revision: Some(revision),
        action: Some(action.to_owned()),
        reason: Some("Second administrator delivery review".into()),
        request_id: Some(format!("{tag}-{action}-{revision}")),
    };

    setup
        .roles
        .put(&requester.key, ProjectRole::Member.as_str().into())
        .await?;
    assert_eq!(
        app.clone()
            .oneshot(requester.post(CONTROL, control(1, "request_review", "r").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    setup
        .roles
        .put(&requester.key, ProjectRole::Administrator.as_str().into())
        .await?;

    let requested = app
        .clone()
        .oneshot(requester.post(CONTROL, control(1, "request_review", "r").encode_to_vec())?)
        .await?;
    assert_eq!(requested.status(), StatusCode::OK);
    let bytes = to_bytes(requested.into_body(), 65536).await?;
    assert!(!String::from_utf8_lossy(&bytes).contains("payment retry"));
    let pending = ControlHandoffResponse::decode_from_slice(&bytes)?;
    assert_eq!(pending.entry.revision, Some(2));
    assert_eq!(pending.entry.status.as_deref(), Some("awaiting_review"));
    assert_eq!(
        app.clone()
            .oneshot(requester.post(CONTROL, control(1, "request_review", "r").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::OK
    );

    // The second person must be able to find the hold after a replacement
    // host replays the database without the requester's client state.
    server.stop().await.map_err(|_| anyhow::anyhow!("stop before review"))?;
    drop(app);
    drop(host);
    service.drain().await?;
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let app = approver.router(&setup, &host);
    let reviews = async || -> Result<Vec<HandoffActivity>> {
        let response = app
            .clone()
            .oneshot(approver.post(ACTIVITY, query.encode_to_vec())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 65536).await?;
        let raw = String::from_utf8_lossy(&bytes);
        assert!(!raw.contains("payment retry"));
        assert!(!raw.contains("Second administrator delivery review"));
        Ok(GetActivityResponse::decode_from_slice(&bytes)?
            .entries
            .into_iter()
            .filter(|row| row.status.as_deref() == Some("awaiting_review"))
            .collect())
    };
    let held = reviews().await?;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].handoff_id.as_deref(), Some(handoff.as_str()));
    assert_eq!(held[0].revision, Some(2));
    assert_eq!(held[0].sender_agent_id.as_deref(), Some("quinn"));
    assert_eq!(held[0].recipient_agent_id.as_deref(), Some("remy"));

    host.reconcile(1).await?;
    assert!(!remy.prepare_batch(&prepare).await?.batch.is_set());
    assert_eq!(
        app.clone()
            .oneshot(approver.post(CONTROL, control(2, "pause", "a").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.clone()
            .oneshot(requester.post(CONTROL, control(2, "approve_delivery", "r").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );

    setup.roles.delete(&approver.key).await?;
    let hidden = app
        .clone()
        .oneshot(approver.post(ACTIVITY, query.encode_to_vec())?)
        .await?;
    assert_eq!(hidden.status(), StatusCode::FORBIDDEN);
    let denied = to_bytes(hidden.into_body(), 65536).await?;
    assert!(!String::from_utf8_lossy(&denied).contains(&handoff));
    assert_eq!(
        app.clone()
            .oneshot(approver.post(CONTROL, control(2, "approve_delivery", "a").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    setup
        .roles
        .put(&approver.key, ProjectRole::Administrator.as_str().into())
        .await?;

    let approved = app
        .clone()
        .oneshot(approver.post(CONTROL, control(2, "approve_delivery", "a").encode_to_vec())?)
        .await?;
    assert_eq!(approved.status(), StatusCode::OK);
    let bytes = to_bytes(approved.into_body(), 65536).await?;
    let released = ControlHandoffResponse::decode_from_slice(&bytes)?;
    assert_eq!(released.entry.revision, Some(3));
    assert_eq!(released.entry.status.as_deref(), Some("accepted"));
    assert_eq!(
        app.clone()
            .oneshot(approver.post(CONTROL, control(2, "approve_delivery", "a").encode_to_vec())?)
            .await?
            .status(),
        StatusCode::OK
    );

    assert!(reviews().await?.is_empty());
    host.reconcile(2).await?;
    let delivered = remy.prepare_batch(&prepare).await?;
    assert_eq!(delivered.messages.len(), 1);
    assert_eq!(delivered.messages[0].metadata, accepted.message);
    assert!(
        delivered.messages[0]
            .text
            .as_deref()
            .is_some_and(|text| text.contains("payment retry"))
    );

    let history_page = async |operator: &Operator, cursor| -> Result<GetHandoffHistoryResponse> {
        let response = app
            .clone()
            .oneshot(operator.post(HISTORY, history(cursor).encode_to_vec())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 65536).await?;
        let raw = String::from_utf8_lossy(&bytes);
        assert!(!raw.contains("Review the payment retry after a timeout"));
        assert!(!raw.contains("r-request_review-"));
        assert!(!raw.contains("a-approve_delivery-"));
        Ok(GetHandoffHistoryResponse::decode_from_slice(&bytes)?)
    };
    let page = history_page(&approver, None).await?;
    assert_eq!(page.next_before_revision, Some(0));
    assert_eq!(page.decisions.len(), 2);
    assert_eq!(page.decisions[0].revision, Some(3));
    assert_eq!(page.decisions[0].action.as_deref(), Some("approve_delivery"));
    assert_eq!(
        &membership_key_for(
            "shop",
            page.decisions[0]
                .actor_id
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("missing approver actor"))?
        ),
        &approver.key
    );
    assert_eq!(page.decisions[1].revision, Some(2));
    assert_eq!(page.decisions[1].action.as_deref(), Some("request_review"));
    assert_eq!(
        &membership_key_for(
            "shop",
            page.decisions[1]
                .actor_id
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("missing requester actor"))?
        ),
        &requester.key
    );
    assert_ne!(page.decisions[0].actor_id, page.decisions[1].actor_id);
    for decision in &page.decisions {
        assert_eq!(decision.reason.as_deref(), Some("Second administrator delivery review"));
        assert!(decision.timestamp_ms.is_some_and(|value| value > 0));
    }

    setup.roles.delete(&approver.key).await?;
    assert_eq!(
        app.clone()
            .oneshot(approver.post(HISTORY, history(None).encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.clone()
            .oneshot(approver.post(ACTIVITY, query.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
