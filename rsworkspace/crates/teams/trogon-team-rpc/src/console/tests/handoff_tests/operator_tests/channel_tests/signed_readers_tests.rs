use super::*;

#[tokio::test]
async fn signed_people_and_agent_keep_independent_unread_across_replacement_and_revocation() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let (admin, member) = Operator::pair().await?;
    setup
        .roles
        .put(&admin.key, ProjectRole::Administrator.as_str().into())
        .await?;
    setup
        .roles
        .put(&member.key, ProjectRole::Member.as_str().into())
        .await?;
    let app = admin.router(&setup, &host);
    let create = CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
    };
    invoke(&app, &admin, "CreateChannel", &create, StatusCode::OK).await?;
    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(revision),
    };
    invoke(&app, &admin, "JoinChannel", &join(1), StatusCode::OK).await?;
    invoke(&app, &member, "JoinChannel", &join(2), StatusCode::OK).await?;
    broker.rpc("remy").await?.enroll(&enrollment("remy", "one")).await?;
    let agent = broker.channels("remy").await?;
    assert_eq!(agent.join_channel(&join(3)).await?.revision, Some(4));

    let person = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(4),
        request_id: Some("review".into()),
        text: Some("Can we retry?".into()),
        mentions: vec!["agent:remy".into()],
        reply_to: None,
    };
    let accepted = invoke(&app, &admin, "PostToChannel", &person, StatusCode::OK).await?;
    let receipt = PostToChannelResponse::decode_from_slice(&accepted)?;
    let reply = PostToChannelRequest {
        expected_revision: Some(5),
        request_id: Some("agent-reply".into()),
        text: Some("Retry released".into()),
        mentions: vec![],
        reply_to: receipt.message_id.clone(),
        ..person.clone()
    };
    let agent_receipt = agent.post_to_channel(&reply).await?;
    assert_eq!(agent_receipt.revision, Some(6));
    assert_eq!(listed(&app, &admin).await?.channels[0].unread_posts, Some(2));
    assert_eq!(listed(&app, &member).await?.channels[0].unread_posts, Some(2));
    assert_eq!(agent.list_channels(&list()).await?.channels[0].unread_posts, Some(2));

    invoke(
        &app,
        &admin,
        "AdvanceReaderCursor",
        &AdvanceReaderCursorRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: read().channel_id,
            expected_revision: Some(6),
            cursor: receipt.revision,
        },
        StatusCode::OK,
    )
    .await?;
    assert_eq!(listed(&app, &admin).await?.channels[0].unread_posts, Some(1));
    assert_eq!(listed(&app, &member).await?.channels[0].unread_posts, Some(2));
    assert_eq!(agent.list_channels(&list()).await?.channels[0].unread_posts, Some(2));
    let admin_view = page(&app, &admin).await?;
    let member_view = page(&app, &member).await?;
    assert_eq!(admin_view.cursor, receipt.revision);
    assert_eq!(admin_view.posts[0].message_id, agent_receipt.message_id);
    assert_eq!(member_view.cursor, Some(3));
    assert_eq!(member_view.posts[0].message_id, receipt.message_id);

    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(app);
    drop(host);

    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let app = admin.router(&setup, &host);
    let agent = broker.channels("remy").await?;
    assert_eq!(listed(&app, &admin).await?.channels[0].unread_posts, Some(1));
    assert_eq!(listed(&app, &member).await?.channels[0].unread_posts, Some(2));
    assert_eq!(page(&app, &admin).await?.cursor, receipt.revision);
    assert_eq!(page(&app, &member).await?.cursor, member_view.cursor);

    setup.roles.delete(&member.key).await?;
    invoke(&app, &member, "ListChannels", &list(), StatusCode::FORBIDDEN).await?;
    invoke(&app, &member, "ReadChannel", &read(), StatusCode::FORBIDDEN).await?;

    let follow_up = PostToChannelRequest {
        expected_revision: Some(7),
        request_id: Some("agent-follow-up".into()),
        text: Some("Need a human ack".into()),
        mentions: vec![],
        reply_to: agent_receipt.message_id.clone(),
        ..person.clone()
    };
    let follow = agent.post_to_channel(&follow_up).await?;
    assert_eq!(follow.revision, Some(8));
    assert_eq!(listed(&app, &admin).await?.channels[0].unread_posts, Some(2));
    let mut next = read();
    next.after_revision = agent_receipt.revision;
    invoke(&app, &member, "ReadChannel", &next, StatusCode::FORBIDDEN).await?;
    let delivered =
        ReadChannelResponse::decode_from_slice(&invoke(&app, &admin, "ReadChannel", &next, StatusCode::OK).await?)?;
    assert_eq!(delivered.posts.len(), 1);
    assert_eq!(delivered.posts[0].message_id, follow.message_id);
    assert_eq!(delivered.posts[0].text, follow_up.text);
    let ack = PostToChannelRequest {
        expected_revision: follow.revision,
        request_id: Some("human-ack".into()),
        text: Some("Acked".into()),
        mentions: vec![],
        reply_to: delivered.posts[0].message_id.clone(),
        ..person
    };
    invoke(&app, &member, "PostToChannel", &ack, StatusCode::FORBIDDEN).await?;
    invoke(&app, &admin, "PostToChannel", &ack, StatusCode::OK).await?;
    next.after_revision = follow.revision;
    let received = agent.read_channel(&next).await?;
    assert_eq!(received.posts.len(), 1);
    assert_eq!(received.posts[0].reply_to, follow.message_id);
    assert_eq!(received.posts[0].text, ack.text);
    assert_eq!(received.posts[0].sender, member_view.posts[0].sender);
    invoke(&app, &member, "ListChannels", &list(), StatusCode::FORBIDDEN).await?;

    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
