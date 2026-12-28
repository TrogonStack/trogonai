use super::*;

#[tokio::test]
async fn signed_control_fails_closed_during_authority_loss_then_recovers_without_duplicates() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let accepted = quinn.send(&assignment(&lead, &reviewer, "outage-1")).await?;
    let pause = ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: accepted.message.message_id.clone(),
        expected_revision: Some(1),
        action: Some("pause".into()),
        reason: Some("Hold delivery while authority recovers".into()),
        request_id: Some("outage-pause-1".into()),
    };
    let pause_body = pause.encode_to_vec();
    let app = operator.router(&setup, &host);

    // Disconnect the host JetStream client only. The broker and durable account stay alive.
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    service.drain().await?;
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, pause_body.clone())?)
            .await?
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    drop(app);
    drop(host);

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
    for _ in 0..2 {
        let response = app.clone().oneshot(operator.post(CONTROL, pause_body.clone())?).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 65536).await?;
        let updated = ControlHandoffResponse::decode_from_slice(&bytes)?;
        assert_eq!(updated.entry.revision, Some(2));
        assert_eq!(updated.entry.status.as_deref(), Some("paused"));
        assert_eq!(updated.entry.handoff_id, accepted.message.message_id);
    }

    let history = GetHandoffHistoryRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: accepted.message.message_id.clone(),
        before_revision: None,
    };
    let response = app
        .clone()
        .oneshot(operator.post(HISTORY, history.encode_to_vec())?)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let page = GetHandoffHistoryResponse::decode_from_slice(&to_bytes(response.into_body(), 65536).await?)?;
    assert_eq!(page.decisions.len(), 1);
    assert_eq!(page.decisions[0].revision, Some(2));
    assert_eq!(page.decisions[0].action.as_deref(), Some("pause"));
    assert_eq!(
        page.decisions[0].reason.as_deref(),
        Some("Hold delivery while authority recovers")
    );

    let activity = operator.activity(&setup, &host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].handoff_id, accepted.message.message_id);
    assert_eq!(activity.entries[0].status.as_deref(), Some("paused"));
    assert_eq!(activity.entries[0].revision, Some(2));

    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
