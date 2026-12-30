mod recovery_tests;
mod rotation_tests;
mod signed_readers_tests;

use super::super::denied;
use super::*;
use crate::console::constants::CHANNEL;

pub(super) async fn invoke(
    app: &Router,
    operator: &Operator,
    method: &str,
    request: &impl Message,
    status: StatusCode,
) -> Result<Vec<u8>> {
    let path = format!("{CHANNEL}{method}");
    let response = app
        .clone()
        .oneshot(operator.post(&path, request.encode_to_vec())?)
        .await?;
    assert_eq!(response.status(), status, "{method}");
    if status == StatusCode::OK {
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    let bytes = to_bytes(response.into_body(), 65536).await?;
    if status != StatusCode::OK {
        assert!(!String::from_utf8_lossy(&bytes).contains("Retry released"));
    }
    Ok(bytes.to_vec())
}

fn read() -> ReadChannelRequest {
    ReadChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some("release".into()),
        limit: Some(1),
        after_revision: None,
    }
}

fn list() -> ListChannelsRequest {
    ListChannelsRequest {
        page_size: None,
        after_channel_id: None,
        project_id: setup::project().into(),
        team_id: setup::team().into(),
    }
}

pub(super) async fn listed(app: &Router, operator: &Operator) -> Result<ListChannelsResponse> {
    Ok(ListChannelsResponse::decode_from_slice(
        &invoke(app, operator, "ListChannels", &list(), StatusCode::OK).await?,
    )?)
}

async fn page(app: &Router, operator: &Operator) -> Result<ReadChannelResponse> {
    Ok(ReadChannelResponse::decode_from_slice(
        &invoke(app, operator, "ReadChannel", &read(), StatusCode::OK).await?,
    )?)
}

#[tokio::test]
async fn signed_channel_access_is_rechecked_and_retries_survive_replacement() -> Result<()> {
    let broker = Broker::start().await?;
    let setup = Setup::new(jetstream::new(broker.service().await?)).await?;
    let host = setup.host().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    let create = CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
    };
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    invoke(&app, &operator, "CreateChannel", &create, StatusCode::FORBIDDEN).await?;
    invoke(&app, &operator, "ReadChannel", &read(), StatusCode::NOT_FOUND).await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    invoke(&app, &operator, "CreateChannel", &create, StatusCode::OK).await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    let initial = page(&app, &operator).await?;
    assert_eq!((initial.revision, initial.joined), (Some(1), Some(false)));
    assert_eq!(initial.post_capacity, None);
    let join = JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: initial.revision,
    };
    let mut post = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(2),
        request_id: Some("release-approval".into()),
        text: Some("Retry released".into()),
        ..Default::default()
    };
    invoke(&app, &operator, "PostToChannel", &post, StatusCode::FORBIDDEN).await?;
    invoke(&app, &operator, "JoinChannel", &join, StatusCode::OK).await?;
    let receipt = invoke(&app, &operator, "PostToChannel", &post, StatusCode::OK).await?;
    drop(app);
    drop(host);
    let host = setup.host().await?;
    let app = operator.router(&setup, &host);
    assert_eq!(
        invoke(&app, &operator, "PostToChannel", &post, StatusCode::OK).await?,
        receipt
    );
    post.text = Some("changed".into());
    invoke(&app, &operator, "PostToChannel", &post, StatusCode::CONFLICT).await?;
    let result = page(&app, &operator).await?;
    assert_eq!(result.revision, Some(3));
    assert_eq!(result.post_capacity, Some(ChannelPostCapacity::Available.into()));
    assert_eq!(result.posts.len(), 1);
    assert!(
        result.posts[0]
            .sender
            .as_deref()
            .is_some_and(|id| id.starts_with("person:"))
    );
    assert_eq!(result.posts[0].text.as_deref(), Some("Retry released"));
    assert_eq!(
        result.posts[0].message_id,
        PostToChannelResponse::decode_from_slice(&receipt)?.message_id
    );
    setup.roles.delete(&operator.key).await?;
    invoke(&app, &operator, "ReadChannel", &read(), StatusCode::FORBIDDEN).await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    let archive = ArchiveChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: result.revision,
    };
    invoke(&app, &operator, "ArchiveChannel", &archive, StatusCode::FORBIDDEN).await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    invoke(&app, &operator, "ArchiveChannel", &archive, StatusCode::OK).await?;
    let advance = AdvanceReaderCursorRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(4),
        cursor: result.posts[0].revision,
    };
    invoke(&app, &operator, "AdvanceReaderCursor", &advance, StatusCode::OK).await?;
    let result = page(&app, &operator).await?;
    assert_eq!((result.archived, result.cursor), (Some(true), Some(3)));
    assert_eq!(result.post_capacity, None);
    assert!(result.posts.is_empty());
    let leave = LeaveChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: result.revision,
    };
    invoke(&app, &operator, "LeaveChannel", &leave, StatusCode::OK).await?;
    assert_eq!(page(&app, &operator).await?.joined, Some(false));
    Ok(())
}

#[tokio::test]
async fn signed_person_and_managed_agent_share_only_current_channel_posts() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let app = operator.router(&setup, &host);
    let create = CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
    };
    invoke(&app, &operator, "CreateChannel", &create, StatusCode::OK).await?;
    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(revision),
    };
    invoke(&app, &operator, "JoinChannel", &join(1), StatusCode::OK).await?;
    let remy = broker.rpc("remy").await?;
    let agent = broker.channels("remy").await?;
    assert!(agent.read_channel(&read()).await.is_err_and(denied));
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let mut foreign = read();
    foreign.project_id = ProjectId { value: "other".into() }.into();
    assert!(agent.read_channel(&foreign).await.is_err_and(denied));
    let mut foreign = read();
    foreign.team_id = TeamId {
        value: Some("other".into()),
    }
    .into();
    assert!(agent.read_channel(&foreign).await.is_err_and(denied));
    let unjoined = agent.read_channel(&read()).await?;
    assert_eq!(unjoined.joined, Some(false));
    assert_eq!(unjoined.post_capacity, None);
    assert_eq!(agent.join_channel(&join(2)).await?.revision, Some(3));
    let person = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(3),
        request_id: Some("review".into()),
        text: Some("Can we retry?".into()),
        mentions: vec!["agent:remy".into()],
        reply_to: None,
    };
    let accepted = invoke(&app, &operator, "PostToChannel", &person, StatusCode::OK).await?;
    let receipt = PostToChannelResponse::decode_from_slice(&accepted)?;
    drop(agent);
    let agent = broker.channels("remy").await?;
    let view = agent.read_channel(&read()).await?;
    assert_eq!(view.post_capacity, Some(ChannelPostCapacity::Available.into()));
    assert_eq!(view.posts.len(), 1);
    assert_eq!(view.posts[0].message_id, receipt.message_id);
    assert_eq!(view.posts[0].mentions, ["agent:remy"]);
    assert_eq!(view.posts[0].text.as_deref(), Some("Can we retry?"));
    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(1));
    assert_eq!(agent.list_channels(&list()).await?.channels[0].unread_posts, Some(1));
    let reply = PostToChannelRequest {
        expected_revision: view.revision,
        text: Some("Retry released".into()),
        mentions: vec![],
        reply_to: receipt.message_id.clone(),
        ..person.clone()
    };
    let response = agent.post_to_channel(&reply).await?;
    assert_ne!(response.message_id, receipt.message_id);
    assert_eq!(response.revision, Some(5));
    assert_eq!(agent.post_to_channel(&reply).await?, response);
    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(2));
    assert_eq!(agent.list_channels(&list()).await?.channels[0].unread_posts, Some(2));
    let mark = AdvanceReaderCursorRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(5),
        cursor: receipt.revision,
    };
    invoke(&app, &operator, "AdvanceReaderCursor", &mark, StatusCode::OK).await?;
    let visible = page(&app, &operator).await?;
    assert_eq!(visible.posts.len(), 1);
    assert_eq!(visible.posts[0].sender.as_deref(), Some("agent:remy"));
    assert_eq!(visible.posts[0].reply_to, receipt.message_id);
    assert_eq!(visible.posts[0].text, reply.text);
    assert_eq!(agent.read_channel(&read()).await?.posts, view.posts);
    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(1));
    assert_eq!(agent.list_channels(&list()).await?.channels[0].unread_posts, Some(2));
    let batch = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert!(!batch.batch.is_set());
    setup.remove_remy().await?;
    assert!(agent.read_channel(&read()).await.is_err_and(denied));
    assert!(agent.post_to_channel(&reply).await.is_err_and(denied));
    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn signed_person_and_managed_agent_list_authorized_channel_summaries() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    let app = operator.router(&setup, &host);
    assert!(listed(&app, &operator).await?.channels.is_empty());
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let create = |channel_id: &str| CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(channel_id.into()),
    };
    invoke(&app, &operator, "CreateChannel", &create("zeta"), StatusCode::OK).await?;
    invoke(&app, &operator, "CreateChannel", &create("alpha"), StatusCode::OK).await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    let initial = listed(&app, &operator).await?;
    assert_eq!(
        initial
            .channels
            .iter()
            .map(|channel| (
                channel.channel_id.as_deref(),
                channel.revision,
                channel.joined,
                channel.archived,
                channel.unread_posts
            ))
            .collect::<Vec<_>>(),
        [
            (Some("alpha"), Some(1), Some(false), Some(false), None),
            (Some("zeta"), Some(1), Some(false), Some(false), None),
        ]
    );
    let join = JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some("alpha".into()),
        expected_revision: Some(1),
    };
    invoke(&app, &operator, "JoinChannel", &join, StatusCode::OK).await?;
    let remy = broker.rpc("remy").await?;
    let agent = broker.channels("remy").await?;
    assert!(agent.list_channels(&list()).await.is_err_and(denied));
    let _reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let mut foreign = list();
    foreign.project_id = ProjectId { value: "other".into() }.into();
    assert!(agent.list_channels(&foreign).await.is_err_and(denied));
    let mut foreign = list();
    foreign.team_id = TeamId {
        value: Some("other".into()),
    }
    .into();
    assert!(agent.list_channels(&foreign).await.is_err_and(denied));
    let agent_view = agent.list_channels(&list()).await?;
    assert_eq!(
        agent_view
            .channels
            .iter()
            .map(|channel| (
                channel.channel_id.as_deref(),
                channel.revision,
                channel.joined,
                channel.archived,
                channel.unread_posts
            ))
            .collect::<Vec<_>>(),
        [
            (Some("alpha"), Some(2), Some(false), Some(false), None),
            (Some("zeta"), Some(1), Some(false), Some(false), None),
        ]
    );
    assert_eq!(
        listed(&app, &operator)
            .await?
            .channels
            .iter()
            .map(|channel| (channel.channel_id.as_deref(), channel.joined, channel.unread_posts))
            .collect::<Vec<_>>(),
        [(Some("alpha"), Some(true), Some(0)), (Some("zeta"), Some(false), None),]
    );
    setup.roles.delete(&operator.key).await?;
    invoke(&app, &operator, "ListChannels", &list(), StatusCode::FORBIDDEN).await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let archive = ArchiveChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some("zeta".into()),
        expected_revision: Some(1),
    };
    invoke(&app, &operator, "ArchiveChannel", &archive, StatusCode::OK).await?;
    assert_eq!(
        listed(&app, &operator)
            .await?
            .channels
            .iter()
            .map(|channel| {
                (
                    channel.channel_id.as_deref(),
                    channel.joined,
                    channel.archived,
                    channel.unread_posts,
                )
            })
            .collect::<Vec<_>>(),
        [
            (Some("alpha"), Some(true), Some(false), Some(0)),
            (Some("zeta"), Some(false), Some(true), None),
        ]
    );
    setup.remove_remy().await?;
    assert!(agent.list_channels(&list()).await.is_err_and(denied));
    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn channel_pages_cross_the_legacy_limit_and_recheck_both_callers() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let app = operator.router(&setup, &host);
    for n in (0..129).rev() {
        let create = CreateChannelRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: Some(format!("room-{n:03}")),
        };
        invoke(&app, &operator, "CreateChannel", &create, StatusCode::OK).await?;
    }
    invoke(&app, &operator, "ListChannels", &list(), StatusCode::TOO_MANY_REQUESTS).await?;
    for (size, after) in [
        (None, Some("room-000")),
        (Some(0), None),
        (Some(129), None),
        (Some(1), Some(" ")),
    ] {
        let invalid = ListChannelsRequest {
            page_size: size,
            after_channel_id: after.map(str::to_owned),
            ..list()
        };
        invoke(&app, &operator, "ListChannels", &invalid, StatusCode::BAD_REQUEST).await?;
    }
    let start = ListChannelsRequest {
        page_size: Some(128),
        ..list()
    };
    let first = ListChannelsResponse::decode_from_slice(
        &invoke(&app, &operator, "ListChannels", &start, StatusCode::OK).await?,
    )?;
    assert_eq!(first.channels.len(), 128);
    for (n, row) in first.channels.iter().enumerate() {
        assert_eq!(row.channel_id, Some(format!("room-{n:03}")));
    }
    assert_eq!(first.next_after_channel_id.as_deref(), Some("room-127"));
    let next = ListChannelsRequest {
        after_channel_id: first.next_after_channel_id,
        ..start
    };
    let last = ListChannelsResponse::decode_from_slice(
        &invoke(&app, &operator, "ListChannels", &next, StatusCode::OK).await?,
    )?;
    assert_eq!(last.channels.len(), 1);
    assert_eq!(last.channels[0].channel_id.as_deref(), Some("room-128"));
    assert_eq!(last.next_after_channel_id, None);
    broker.rpc("remy").await?.enroll(&enrollment("remy", "one")).await?;
    let agent = broker.channels("remy").await?;
    assert_eq!(agent.list_channels(&next).await?, last);
    if let Some(mut cli) = broker.channel_process("remy")? {
        cli.args(["list", "--page-size", "1", "--after-channel-id", "room-126"]);
        let output = run_command(cli, None).await?;
        assert!(output.status.success());
        #[derive(serde::Deserialize)]
        struct DirectoryPage {
            next_after_channel_id: String,
            channels: Vec<DirectoryRow>,
        }
        #[derive(serde::Deserialize)]
        struct DirectoryRow {
            channel_id: String,
        }
        let page: DirectoryPage = serde_json::from_slice(&output.stdout)?;
        assert_eq!(page.next_after_channel_id, "room-127");
        assert_eq!(page.channels.len(), 1);
        assert_eq!(page.channels[0].channel_id, "room-127");
    }
    // The proposed name is occupied on the second page. Even an unjoined
    // caller can check directory metadata without reading channel contents.
    if let Some(mut cli) = broker.channel_process("remy")? {
        cli.args([
            "--channel",
            "room-000",
            "rotate-preflight",
            "--successor",
            "room-128",
            "--revision",
            "1",
        ]);
        let output = run_command(cli, None).await?;
        assert!(output.status.success());
        let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(report["ready"], false);
        assert_eq!(report["blockers"], serde_json::Value::from(vec!["successor_exists"]));
        assert_eq!(report["history_slots_remaining"], 4095);
        assert_eq!(agent.list_channels(&next).await?, last);
    }
    setup.roles.delete(&operator.key).await?;
    invoke(&app, &operator, "ListChannels", &next, StatusCode::FORBIDDEN).await?;
    setup.remove_remy().await?;
    assert!(agent.list_channels(&next).await.is_err_and(denied));
    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn read_pages_without_advancing_the_durable_cursor() -> Result<()> {
    let broker = Broker::start().await?;
    let setup = Setup::new(jetstream::new(broker.service().await?)).await?;
    let host = setup.host().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let create = CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
    };
    invoke(&app, &operator, "CreateChannel", &create, StatusCode::OK).await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    invoke(
        &app,
        &operator,
        "JoinChannel",
        &JoinChannelRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: read().channel_id,
            expected_revision: Some(1),
        },
        StatusCode::OK,
    )
    .await?;
    for (expected, request_id, text) in [(2, "one", "first"), (3, "two", "second"), (4, "three", "third")] {
        let post = PostToChannelRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: read().channel_id,
            expected_revision: Some(expected),
            request_id: Some(request_id.into()),
            text: Some(text.into()),
            ..Default::default()
        };
        invoke(&app, &operator, "PostToChannel", &post, StatusCode::OK).await?;
    }
    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(3));
    let first = page(&app, &operator).await?;
    assert_eq!(first.cursor, Some(2));
    assert_eq!(first.posts.len(), 1);
    assert_eq!(first.posts[0].text.as_deref(), Some("first"));
    let first_revision = first.posts[0]
        .revision
        .ok_or_else(|| anyhow::anyhow!("first post revision"))?;
    let mut continue_from = read();
    continue_from.after_revision = Some(first_revision);
    let second = ReadChannelResponse::decode_from_slice(
        &invoke(&app, &operator, "ReadChannel", &continue_from, StatusCode::OK).await?,
    )?;
    assert_eq!(second.cursor, Some(2));
    assert_eq!(second.posts.len(), 1);
    assert_eq!(second.posts[0].text.as_deref(), Some("second"));
    let third = ReadChannelResponse::decode_from_slice(
        &invoke(
            &app,
            &operator,
            "ReadChannel",
            &ReadChannelRequest {
                after_revision: second.posts[0].revision,
                ..continue_from.clone()
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    assert_eq!(third.cursor, Some(2));
    assert_eq!(third.posts.len(), 1);
    assert_eq!(third.posts[0].text.as_deref(), Some("third"));
    let beyond = ReadChannelResponse::decode_from_slice(
        &invoke(
            &app,
            &operator,
            "ReadChannel",
            &ReadChannelRequest {
                after_revision: third.posts[0].revision,
                ..continue_from
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    assert_eq!(beyond.cursor, Some(2));
    assert!(beyond.posts.is_empty());
    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(3));
    let still_first = page(&app, &operator).await?;
    assert_eq!(still_first.cursor, Some(2));
    assert_eq!(still_first.posts[0].text.as_deref(), Some("first"));
    invoke(
        &app,
        &operator,
        "AdvanceReaderCursor",
        &AdvanceReaderCursorRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: read().channel_id,
            expected_revision: still_first.revision,
            cursor: Some(first_revision),
        },
        StatusCode::OK,
    )
    .await?;
    let after_ack = page(&app, &operator).await?;
    assert_eq!(after_ack.cursor, Some(first_revision));
    assert_eq!(after_ack.posts[0].text.as_deref(), Some("second"));
    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(2));
    let replay = ReadChannelResponse::decode_from_slice(
        &invoke(
            &app,
            &operator,
            "ReadChannel",
            &ReadChannelRequest {
                after_revision: Some(2),
                ..read()
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    assert_eq!(replay.cursor, Some(first_revision));
    assert_eq!(replay.posts[0].text.as_deref(), Some("second"));
    invoke(
        &app,
        &operator,
        "LeaveChannel",
        &LeaveChannelRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: read().channel_id,
            expected_revision: after_ack.revision,
        },
        StatusCode::OK,
    )
    .await?;
    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, None);
    let left_revision = after_ack
        .revision
        .ok_or_else(|| anyhow::anyhow!("revision after leave"))?
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("leave revision overflow"))?;
    invoke(
        &app,
        &operator,
        "JoinChannel",
        &JoinChannelRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: read().channel_id,
            expected_revision: Some(left_revision),
        },
        StatusCode::OK,
    )
    .await?;
    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(0));
    let post_revision = left_revision
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("rejoin post revision overflow"))?;
    let post = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(post_revision),
        request_id: Some("after-rejoin".into()),
        text: Some("after-rejoin".into()),
        ..Default::default()
    };
    invoke(&app, &operator, "PostToChannel", &post, StatusCode::OK).await?;
    let rejoined = page(&app, &operator).await?;
    assert_eq!(rejoined.posts.len(), 1);
    assert_eq!(rejoined.posts[0].text.as_deref(), Some("after-rejoin"));
    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(1));
    let before_rejoin = ReadChannelResponse::decode_from_slice(
        &invoke(
            &app,
            &operator,
            "ReadChannel",
            &ReadChannelRequest {
                after_revision: Some(first_revision),
                ..read()
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    assert_eq!(before_rejoin.posts.len(), 1);
    assert_eq!(before_rejoin.posts[0].text.as_deref(), Some("after-rejoin"));
    Ok(())
}

#[tokio::test]
async fn archived_readers_drain_old_history_and_opt_into_successor_across_host_replacement_over_tls() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let app = operator.router(&setup, &host);

    const OLD: &str = "briefing";
    const NEXT: &str = "briefing-next";
    let scope = |channel_id: &str| CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(channel_id.into()),
    };
    let join = |channel_id: &str, revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(channel_id.into()),
        expected_revision: Some(revision),
    };
    let read = |channel_id: &str, after_revision| ReadChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(channel_id.into()),
        limit: Some(8),
        after_revision,
    };
    let advance = |channel_id: &str, expected_revision, cursor| AdvanceReaderCursorRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(channel_id.into()),
        expected_revision: Some(expected_revision),
        cursor: Some(cursor),
    };

    invoke(&app, &operator, "CreateChannel", &scope(OLD), StatusCode::OK).await?;
    invoke(&app, &operator, "JoinChannel", &join(OLD, 1), StatusCode::OK).await?;
    broker.rpc("remy").await?.enroll(&enrollment("remy", "one")).await?;
    broker.rpc("quinn").await?.enroll(&enrollment("quinn", "one")).await?;
    let remy = broker.channels("remy").await?;
    let quinn = broker.channels("quinn").await?;
    assert_eq!(remy.join_channel(&join(OLD, 2)).await?.revision, Some(3));
    assert_eq!(quinn.join_channel(&join(OLD, 3)).await?.revision, Some(4));

    let mut posts = Vec::with_capacity(3);
    for (expected, request_id, text) in [(4, "alpha", "first"), (5, "beta", "second"), (6, "gamma", "third")] {
        let accepted = invoke(
            &app,
            &operator,
            "PostToChannel",
            &PostToChannelRequest {
                project_id: setup::project().into(),
                team_id: setup::team().into(),
                channel_id: Some(OLD.into()),
                expected_revision: Some(expected),
                request_id: Some(request_id.into()),
                text: Some(text.into()),
                ..Default::default()
            },
            StatusCode::OK,
        )
        .await?;
        posts.push(PostToChannelResponse::decode_from_slice(&accepted)?);
    }
    let [first, second, third] = posts.as_slice() else {
        anyhow::bail!("expected three durable posts");
    };
    let first_revision = first.revision.ok_or_else(|| anyhow::anyhow!("first revision"))?;
    let second_revision = second.revision.ok_or_else(|| anyhow::anyhow!("second revision"))?;
    let third_revision = third.revision.ok_or_else(|| anyhow::anyhow!("third revision"))?;
    assert_eq!((first_revision, second_revision, third_revision), (5, 6, 7));

    // Different durable positions before the operator rotates the passive channel.
    assert_eq!(
        remy.advance_reader_cursor(&advance(OLD, 7, first_revision))
            .await?
            .revision,
        Some(8)
    );
    let remy_before = remy.read_channel(&read(OLD, None)).await?;
    assert_eq!(remy_before.cursor, Some(first_revision));
    assert_eq!(
        remy_before
            .posts
            .iter()
            .map(|post| post.text.as_deref())
            .collect::<Vec<_>>(),
        [Some("second"), Some("third")]
    );
    let quinn_before = quinn.read_channel(&read(OLD, None)).await?;
    assert_eq!(quinn_before.cursor, Some(4));
    assert_eq!(
        quinn_before
            .posts
            .iter()
            .map(|post| post.text.as_deref())
            .collect::<Vec<_>>(),
        [Some("first"), Some("second"), Some("third")]
    );

    invoke(
        &app,
        &operator,
        "ArchiveChannel",
        &ArchiveChannelRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: Some(OLD.into()),
            expected_revision: Some(8),
        },
        StatusCode::OK,
    )
    .await?;
    invoke(&app, &operator, "CreateChannel", &scope(NEXT), StatusCode::OK).await?;

    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(app);
    drop(host);

    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
    let remy = broker.channels("remy").await?;
    let quinn = broker.channels("quinn").await?;

    let remy_after = remy.read_channel(&read(OLD, None)).await?;
    assert_eq!((remy_after.archived, remy_after.joined), (Some(true), Some(true)));
    assert_eq!(remy_after.cursor, Some(first_revision));
    assert_eq!(remy_after.post_capacity, None);
    assert_eq!(
        remy_after
            .posts
            .iter()
            .map(|post| (post.revision, post.text.as_deref(), post.message_id.as_deref()))
            .collect::<Vec<_>>(),
        [
            (Some(second_revision), Some("second"), second.message_id.as_deref()),
            (Some(third_revision), Some("third"), third.message_id.as_deref()),
        ]
    );
    let quinn_after = quinn.read_channel(&read(OLD, None)).await?;
    assert_eq!((quinn_after.archived, quinn_after.joined), (Some(true), Some(true)));
    assert_eq!(quinn_after.cursor, Some(4));
    assert_eq!(
        quinn_after
            .posts
            .iter()
            .map(|post| (post.revision, post.text.as_deref(), post.message_id.as_deref()))
            .collect::<Vec<_>>(),
        [
            (Some(first_revision), Some("first"), first.message_id.as_deref()),
            (Some(second_revision), Some("second"), second.message_id.as_deref()),
            (Some(third_revision), Some("third"), third.message_id.as_deref()),
        ]
    );

    let archived_revision = remy_after
        .revision
        .ok_or_else(|| anyhow::anyhow!("archived channel revision"))?;
    assert_eq!(
        remy.advance_reader_cursor(&advance(OLD, archived_revision, third_revision))
            .await?
            .revision,
        Some(archived_revision + 1)
    );
    let remy_caught_up = remy.read_channel(&read(OLD, None)).await?;
    assert_eq!(remy_caught_up.cursor, Some(third_revision));
    assert!(remy_caught_up.posts.is_empty());
    assert_eq!(
        quinn
            .advance_reader_cursor(&advance(OLD, archived_revision + 1, third_revision))
            .await?
            .revision,
        Some(archived_revision + 2)
    );
    let quinn_caught_up = quinn.read_channel(&read(OLD, None)).await?;
    assert_eq!(quinn_caught_up.cursor, Some(third_revision));
    assert!(quinn_caught_up.posts.is_empty());

    let remy_directory = remy.list_channels(&list()).await?;
    let quinn_directory = quinn.list_channels(&list()).await?;
    assert_eq!(
        remy_directory
            .channels
            .iter()
            .map(|channel| {
                (
                    channel.channel_id.as_deref(),
                    channel.joined,
                    channel.archived,
                    channel.unread_posts,
                )
            })
            .collect::<Vec<_>>(),
        [
            (Some(OLD), Some(true), Some(true), Some(0)),
            (Some(NEXT), Some(false), Some(false), None),
        ]
    );
    assert_eq!(remy_directory.channels, quinn_directory.channels);

    // Opt into the successor independently; the archived membership is not inherited.
    assert_eq!(remy.join_channel(&join(NEXT, 1)).await?.revision, Some(2));
    assert_eq!(
        remy.list_channels(&list())
            .await?
            .channels
            .iter()
            .map(|channel| (channel.channel_id.as_deref(), channel.joined, channel.unread_posts))
            .collect::<Vec<_>>(),
        [(Some(OLD), Some(true), Some(0)), (Some(NEXT), Some(true), Some(0)),]
    );
    assert_eq!(
        quinn
            .list_channels(&list())
            .await?
            .channels
            .iter()
            .map(|channel| (channel.channel_id.as_deref(), channel.joined, channel.unread_posts))
            .collect::<Vec<_>>(),
        [(Some(OLD), Some(true), Some(0)), (Some(NEXT), Some(false), None),]
    );
    let unjoined = quinn.read_channel(&read(NEXT, None)).await?;
    assert_eq!((unjoined.joined, unjoined.archived), (Some(false), Some(false)));
    assert_eq!(unjoined.post_capacity, None);
    assert!(unjoined.posts.is_empty());

    assert_eq!(quinn.join_channel(&join(NEXT, 2)).await?.revision, Some(3));
    invoke(&app, &operator, "JoinChannel", &join(NEXT, 3), StatusCode::OK).await?;
    let successor_post = PostToChannelResponse::decode_from_slice(
        &invoke(
            &app,
            &operator,
            "PostToChannel",
            &PostToChannelRequest {
                project_id: setup::project().into(),
                team_id: setup::team().into(),
                channel_id: Some(NEXT.into()),
                expected_revision: Some(4),
                request_id: Some("successor-note".into()),
                text: Some("carry forward".into()),
                ..Default::default()
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    let remy_successor = remy.read_channel(&read(NEXT, None)).await?;
    assert_eq!(remy_successor.joined, Some(true));
    assert_eq!(remy_successor.posts.len(), 1);
    assert_eq!(remy_successor.posts[0].text.as_deref(), Some("carry forward"));
    assert_eq!(remy_successor.posts[0].message_id, successor_post.message_id);
    let quinn_successor = quinn.read_channel(&read(NEXT, None)).await?;
    assert_eq!(quinn_successor.joined, Some(true));
    assert_eq!(quinn_successor.posts.len(), 1);
    assert_eq!(quinn_successor.posts[0].text.as_deref(), Some("carry forward"));
    assert_eq!(
        remy.list_channels(&list())
            .await?
            .channels
            .iter()
            .map(|channel| (channel.channel_id.as_deref(), channel.unread_posts))
            .collect::<Vec<_>>(),
        [(Some(OLD), Some(0)), (Some(NEXT), Some(1))]
    );
    assert_eq!(
        quinn
            .list_channels(&list())
            .await?
            .channels
            .iter()
            .map(|channel| (channel.channel_id.as_deref(), channel.unread_posts))
            .collect::<Vec<_>>(),
        [(Some(OLD), Some(0)), (Some(NEXT), Some(1))]
    );
    assert_eq!(
        listed(&app, &operator)
            .await?
            .channels
            .iter()
            .map(|channel| (channel.channel_id.as_deref(), channel.unread_posts))
            .collect::<Vec<_>>(),
        [(Some(OLD), Some(3)), (Some(NEXT), Some(1))]
    );

    setup.roles.delete(&operator.key).await?;
    invoke(
        &app,
        &operator,
        "CreateChannel",
        &scope("briefing-stale"),
        StatusCode::FORBIDDEN,
    )
    .await?;
    invoke(
        &app,
        &operator,
        "ArchiveChannel",
        &ArchiveChannelRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: Some(NEXT.into()),
            expected_revision: Some(5),
        },
        StatusCode::FORBIDDEN,
    )
    .await?;
    invoke(&app, &operator, "ReadChannel", &read(OLD, None), StatusCode::FORBIDDEN).await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    invoke(&app, &operator, "ReadChannel", &read(OLD, None), StatusCode::OK).await?;

    setup.remove_remy().await?;
    assert!(remy.read_channel(&read(OLD, None)).await.is_err_and(denied));
    assert!(remy.read_channel(&read(NEXT, None)).await.is_err_and(denied));
    assert_eq!(
        quinn.read_channel(&read(NEXT, None)).await?.posts[0].text.as_deref(),
        Some("carry forward")
    );

    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
