use super::*;

#[tokio::test]
async fn signed_activity_cursor_requires_current_admin_and_visible_participants() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    for key in ["first", "second", "third"] {
        quinn.send(&assignment(&lead, &reviewer, key)).await?;
    }

    let latest = operator.activity(&setup, &host).await?;
    assert_eq!(latest.entries.len(), 3);
    assert_eq!(latest.next_before_handoff_id, None);
    let request = |before: Option<String>| {
        let mut input = query();
        input.before_handoff_id = before;
        operator.post(ACTIVITY, input.encode_to_vec())
    };
    let app = operator.router(&setup, &host);
    let cursor = latest.entries[0].handoff_id.clone();
    let response = app.clone().oneshot(request(cursor.clone())?).await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 65536).await?;
    assert!(!String::from_utf8_lossy(&bytes).contains("payment retry"));
    let older = GetActivityResponse::decode_from_slice(&bytes)?;
    assert_eq!(older.entries, latest.entries[1..]);
    assert_eq!(older.next_before_handoff_id, None);
    assert_eq!(
        app.clone().oneshot(request(Some(String::new()))?).await?.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        app.clone().oneshot(request(Some("unknown".into()))?).await?.status(),
        StatusCode::NOT_FOUND
    );

    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    assert_eq!(
        app.clone().oneshot(request(cursor.clone())?).await?.status(),
        StatusCode::FORBIDDEN
    );
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    setup.remove_remy().await?;
    assert_eq!(app.oneshot(request(cursor)?).await?.status(), StatusCode::NOT_FOUND);
    assert!(operator.activity(&setup, &host).await?.entries.is_empty());
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}

#[tokio::test]
async fn older_page_recovers_a_blocked_handoff_after_host_replacement() -> Result<()> {
    // Each sender can accept at most ten new messages per minute.
    let senders = ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10"];
    let names = senders.into_iter().chain(["remy"]).collect::<Vec<_>>();
    let callers = names.iter().map(|&name| (name, name)).collect::<Vec<_>>();
    let broker = Broker::start_with(&names, None).await?;
    let service = broker.service().await?;
    let setup = Setup::with_callers(jetstream::new(service.clone()), &callers).await?;
    let host = setup.host().await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let remy = broker.rpc("remy").await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let mut ids = std::collections::BTreeSet::new();
    let mut blocked = None;
    for name in senders {
        let sender = broker.rpc(name).await?;
        let lead = sender.enroll(&enrollment(name, "one")).await?;
        let count = if name == "s0" { 1 } else { 10 };
        for index in 0..count {
            let result = sender
                .send(&assignment(&lead, &reviewer, &format!("page-{name}-{index}")))
                .await?;
            let id = result
                .message
                .message_id
                .clone()
                .ok_or_else(|| anyhow::anyhow!("missing handoff"))?;
            assert!(ids.insert(id.clone()));
            if name == "s0" {
                blocked = Some(id);
            }
        }
    }
    let latest = operator.activity(&setup, &host).await?;
    assert_eq!(latest.entries.len(), 100);
    assert!(latest.next_before_handoff_id.is_some());
    assert_eq!(latest.next_before_handoff_id, latest.entries[99].handoff_id);
    for entry in latest.entries {
        assert!(ids.remove(entry.handoff_id.as_deref().unwrap_or_default()));
    }
    assert_eq!(ids.len(), 1);
    assert!(ids.contains(blocked.as_deref().unwrap_or_default()));
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    drop(host);
    let replacement = setup.host().await?;
    let app = operator.router(&setup, &replacement);
    let mut input = query();
    input.before_handoff_id = latest.next_before_handoff_id;
    let read = || operator.post(ACTIVITY, input.encode_to_vec());
    let response = app.clone().oneshot(read()?).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let page = GetActivityResponse::decode_from_slice(&to_bytes(response.into_body(), 65536).await?)?;
    assert_eq!(page.next_before_handoff_id, None);
    assert_eq!(page.entries.len(), 1);
    let oldest = &page.entries[0];
    assert_eq!(oldest.handoff_id, blocked);
    let pause = ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: oldest.handoff_id.clone(),
        expected_revision: oldest.revision,
        action: Some("pause".into()),
        reason: Some("Check oldest pending assignment".into()),
        request_id: Some("older-page-pause".into()),
    };
    let response = app
        .clone()
        .oneshot(operator.post(CONTROL, pause.encode_to_vec())?)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let response = app.oneshot(read()?).await?;
    let page = GetActivityResponse::decode_from_slice(&to_bytes(response.into_body(), 65536).await?)?;
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].handoff_id, blocked);
    assert_eq!(page.entries[0].status.as_deref(), Some("paused"));
    assert_eq!(page.entries[0].revision, Some(2));
    Ok(())
}
