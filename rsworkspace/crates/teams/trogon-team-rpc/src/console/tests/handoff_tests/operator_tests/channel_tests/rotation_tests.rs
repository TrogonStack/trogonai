use super::*;

const NEXT: &str = "continue-review";

fn rotate() -> RotateChannelRequest {
    RotateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(3),
        successor_channel_id: Some(NEXT.into()),
        successor_revision: Some(1),
    }
}

fn prepare() -> PrepareChannelRotationRequest {
    PrepareChannelRotationRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(1),
        successor_channel_id: Some(NEXT.into()),
    }
}

async fn create(app: &Router, admin: &Operator, id: Option<String>) -> Result<()> {
    let request = CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: id,
    };
    invoke(app, admin, "CreateChannel", &request, StatusCode::OK).await?;
    Ok(())
}

#[tokio::test]
async fn rotation_requires_authority_and_current_revisions_of_both_channels() -> Result<()> {
    let broker = Broker::start().await?;
    let setup = Setup::new(jetstream::new(broker.service().await?)).await?;
    let host = setup.host().await?;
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
    let request = RotateChannelRequest {
        expected_revision: Some(1),
        ..rotate()
    };
    create(&app, &admin, request.channel_id.clone()).await?;
    invoke(&app, &admin, "RotateChannel", &request, StatusCode::CONFLICT).await?;
    create(&app, &admin, request.successor_channel_id.clone()).await?;
    invoke(&app, &member, "RotateChannel", &request, StatusCode::FORBIDDEN).await?;
    for invalid in [
        RotateChannelRequest {
            successor_channel_id: request.channel_id.clone(),
            ..request.clone()
        },
        RotateChannelRequest {
            successor_channel_id: Some(" ".into()),
            ..request.clone()
        },
        RotateChannelRequest {
            successor_revision: None,
            ..request.clone()
        },
        RotateChannelRequest {
            expected_revision: Some(0),
            ..request.clone()
        },
    ] {
        invoke(&app, &admin, "RotateChannel", &invalid, StatusCode::BAD_REQUEST).await?;
    }
    for stale in [
        rotate(),
        RotateChannelRequest {
            successor_revision: Some(2),
            ..request.clone()
        },
        RotateChannelRequest {
            channel_id: request.successor_channel_id.clone(),
            successor_channel_id: request.channel_id.clone(),
            ..request.clone()
        },
    ] {
        invoke(&app, &admin, "RotateChannel", &stale, StatusCode::CONFLICT).await?;
    }
    let archive = ArchiveChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: request.successor_channel_id.clone(),
        expected_revision: Some(1),
    };
    invoke(&app, &admin, "ArchiveChannel", &archive, StatusCode::OK).await?;
    let closed = RotateChannelRequest {
        successor_revision: Some(2),
        ..request
    };
    invoke(&app, &admin, "RotateChannel", &closed, StatusCode::CONFLICT).await?;
    let unchanged = page(&app, &admin).await?;
    assert_eq!((unchanged.archived, unchanged.revision), (Some(false), Some(1)));
    assert!(unchanged.successor_channel_id.is_none());
    Ok(())
}

#[tokio::test]
async fn preparation_returns_exact_revisions_without_mutation_and_enforces_authority() -> Result<()> {
    let broker = Broker::start().await?;
    let setup = Setup::new(jetstream::new(broker.service().await?)).await?;
    let host = setup.host().await?;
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
    let request = prepare();
    create(&app, &admin, request.channel_id.clone()).await?;
    invoke(&app, &admin, "PrepareChannelRotation", &request, StatusCode::CONFLICT).await?;
    create(&app, &admin, request.successor_channel_id.clone()).await?;
    invoke(&app, &member, "PrepareChannelRotation", &request, StatusCode::FORBIDDEN).await?;
    for invalid in [
        PrepareChannelRotationRequest {
            successor_channel_id: request.channel_id.clone(),
            ..request.clone()
        },
        PrepareChannelRotationRequest {
            successor_channel_id: Some(" ".into()),
            ..request.clone()
        },
        PrepareChannelRotationRequest {
            expected_revision: None,
            ..request.clone()
        },
        PrepareChannelRotationRequest {
            expected_revision: Some(0),
            ..request.clone()
        },
    ] {
        invoke(
            &app,
            &admin,
            "PrepareChannelRotation",
            &invalid,
            StatusCode::BAD_REQUEST,
        )
        .await?;
    }
    for stale in [
        PrepareChannelRotationRequest {
            expected_revision: Some(2),
            ..request.clone()
        },
        PrepareChannelRotationRequest {
            channel_id: request.successor_channel_id.clone(),
            successor_channel_id: request.channel_id.clone(),
            ..request.clone()
        },
    ] {
        invoke(&app, &admin, "PrepareChannelRotation", &stale, StatusCode::CONFLICT).await?;
    }
    let archive = ArchiveChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: request.successor_channel_id.clone(),
        expected_revision: Some(1),
    };
    invoke(&app, &admin, "ArchiveChannel", &archive, StatusCode::OK).await?;
    invoke(&app, &admin, "PrepareChannelRotation", &request, StatusCode::CONFLICT).await?;
    let closed = page(&app, &admin).await?;
    assert_eq!((closed.archived, closed.revision), (Some(false), Some(1)));
    assert!(closed.successor_channel_id.is_none());
    let open = PrepareChannelRotationRequest {
        successor_channel_id: Some("continue-open".into()),
        ..request
    };
    create(&app, &admin, open.successor_channel_id.clone()).await?;
    let prepared = PrepareChannelRotationResponse::decode_from_slice(
        &invoke(&app, &admin, "PrepareChannelRotation", &open, StatusCode::OK).await?,
    )?;
    assert_eq!((prepared.revision, prepared.successor_revision), (Some(1), Some(1)));
    let unchanged = page(&app, &admin).await?;
    assert_eq!((unchanged.archived, unchanged.revision), (Some(false), Some(1)));
    assert!(unchanged.successor_channel_id.is_none());
    let rotation = RotateChannelRequest {
        project_id: open.project_id,
        team_id: open.team_id,
        channel_id: open.channel_id,
        expected_revision: prepared.revision,
        successor_channel_id: open.successor_channel_id,
        successor_revision: prepared.successor_revision,
    };
    invoke(&app, &admin, "RotateChannel", &rotation, StatusCode::OK).await?;
    let rotated = page(&app, &admin).await?;
    assert_eq!(
        (
            rotated.archived,
            rotated.revision,
            rotated.successor_channel_id.as_deref()
        ),
        (Some(true), Some(2), Some("continue-open"))
    );
    Ok(())
}

#[tokio::test]
async fn agent_finds_rotated_channel_after_host_replacement_and_joins_separately() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let admin = Operator::new().await?;
    setup
        .roles
        .put(&admin.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let app = admin.router(&setup, &host);
    create(&app, &admin, read().channel_id).await?;
    create(&app, &admin, Some(NEXT.into())).await?;
    broker.rpc("remy").await?.enroll(&enrollment("remy", "one")).await?;
    let agent = broker.channels("remy").await?;
    let join = JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(1),
    };
    assert_eq!(agent.join_channel(&join).await?.revision, Some(2));
    let post = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(2),
        request_id: Some("review".into()),
        text: Some("Retry released".into()),
        ..Default::default()
    };
    let receipt = agent.post_to_channel(&post).await?;
    assert_eq!(receipt.revision, Some(3));
    drop(agent);
    invoke(&app, &admin, "RotateChannel", &rotate(), StatusCode::OK).await?;
    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(app);
    drop(host);

    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let app = admin.router(&setup, &host);
    let source = page(&app, &admin).await?;
    assert_eq!(
        (source.joined, source.archived, source.revision),
        (Some(false), Some(true), Some(4))
    );
    assert_eq!(source.successor_channel_id.as_deref(), Some(NEXT));
    assert!(source.posts.is_empty());
    invoke(&app, &admin, "RotateChannel", &rotate(), StatusCode::CONFLICT).await?;
    let agent = broker.channels("remy").await?;
    let old = agent.read_channel(&read()).await?;
    assert_eq!(old.successor_channel_id, source.successor_channel_id);
    assert_eq!(old.posts.len(), 1);
    assert_eq!(old.posts[0].message_id, receipt.message_id);
    assert_eq!(agent.post_to_channel(&post).await?, receipt);
    let next = ReadChannelRequest {
        channel_id: old.successor_channel_id,
        ..read()
    };
    let empty = agent.read_channel(&next).await?;
    assert_eq!(
        (empty.revision, empty.joined, empty.cursor),
        (Some(1), Some(false), None)
    );
    assert!(empty.posts.is_empty());
    let next_join = JoinChannelRequest {
        channel_id: next.channel_id.clone(),
        ..join
    };
    assert_eq!(agent.join_channel(&next_join).await?.revision, Some(2));
    let new_post = PostToChannelRequest {
        channel_id: next.channel_id.clone(),
        text: Some("New review".into()),
        ..post
    };
    let new_receipt = agent.post_to_channel(&new_post).await?;
    assert_ne!(new_receipt.message_id, receipt.message_id);
    let received = agent.read_channel(&next).await?;
    assert_eq!(received.posts.len(), 1);
    assert_eq!(received.posts[0].text, new_post.text);
    assert_eq!(agent.read_channel(&read()).await?.revision, Some(4));
    setup.roles.delete(&admin.key).await?;
    invoke(&app, &admin, "ReadChannel", &read(), StatusCode::FORBIDDEN).await?;
    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
