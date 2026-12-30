use super::*;

use std::num::NonZeroU32;

use trogon_decider_runtime::{
    AppendStreamRequest, Event, EventEncode, EventType, Headers, StreamAppend, StreamPosition, StreamWritePrecondition,
};
use trogon_team::{
    CHANNEL_HISTORY_LIMIT, ChannelEvent, ChannelPrincipal, ChannelScope, ChannelStreamId, MemberJoined, MemberLeft,
};
use trogon_team_nats::{ChannelJetStreamStore, ChannelStoreConfig};

const NEXT: &str = "continue-recovery";
const CAPACITY: u32 = 16_777_216;

fn remy() -> Result<ChannelPrincipal> {
    Ok(ChannelPrincipal::new("agent:remy")?)
}

fn scope(channel_id: &str) -> Result<ChannelScope> {
    Ok(ChannelScope::new(
        setup::tenant().value,
        setup::project().value,
        setup::team().value.as_deref().ok_or_else(|| anyhow::anyhow!("team"))?,
        channel_id,
    )?)
}

fn stream(channel_id: &str) -> Result<ChannelStreamId> {
    Ok(ChannelStreamId::try_from(scope(channel_id)?)?)
}

fn envelope(event: ChannelEvent) -> Result<Event> {
    Ok(Event {
        id: format!("{:032x}", event.revision()).parse()?,
        r#type: event.event_type()?.to_owned(),
        content: event.encode()?,
        headers: Headers::empty(),
    })
}

// The first six events come from the signed Console and the enrolled Agent.
// Reproduce a legacy history that spent the remaining slots on membership.
fn full_membership_history(channel_id: &str) -> Result<Vec<Event>> {
    let scope = scope(channel_id)?;
    let visitor = ChannelPrincipal::new("agent:visitor")?;
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let mut events = Vec::with_capacity(limit as usize);
    for revision in 7..=limit {
        let event = if revision % 2 == 1 {
            ChannelEvent::Joined(MemberJoined {
                scope: scope.clone(),
                revision,
                principal: visitor.clone(),
            })
        } else {
            ChannelEvent::Left(MemberLeft {
                scope: scope.clone(),
                revision,
                principal: visitor.clone(),
            })
        };
        events.push(envelope(event)?);
    }
    assert_eq!(events.len() as u64, limit - 6);
    Ok(events)
}

async fn seed_full_channel(js: &async_nats::jetstream::Context, channel_id: &str) -> Result<ChannelJetStreamStore> {
    let capacity = NonZeroU32::new(CAPACITY).ok_or_else(|| anyhow::anyhow!("capacity"))?;
    let store = ChannelJetStreamStore::open(js.clone(), &ChannelStoreConfig::new(setup::tenant(), capacity)?).await?;
    let stream = stream(channel_id)?;
    let history = full_membership_history(channel_id)?;
    let mut precondition =
        StreamWritePrecondition::At(StreamPosition::try_new(ordinary_subject_tip(js, channel_id).await?)?);
    for chunk in history.chunks(256) {
        let result = store
            .append_stream(AppendStreamRequest {
                stream_id: &stream,
                stream_write_precondition: precondition,
                events: chunk.to_vec(),
            })
            .await?;
        precondition = StreamWritePrecondition::At(result.stream_position);
    }
    let (state, events) = store.history(&stream).await?;
    assert_eq!(events.len() as u64, CHANNEL_HISTORY_LIMIT.get());
    assert_eq!(state.snapshot().revision, Some(CHANNEL_HISTORY_LIMIT.get()));
    assert!(state.snapshot().members.contains_key(&remy()?));
    Ok(store)
}

async fn ordinary_subject_tip(js: &async_nats::jetstream::Context, channel_id: &str) -> Result<u64> {
    let tenant = hex::encode(setup::tenant().value.as_bytes());
    let project = hex::encode(setup::project().value.as_bytes());
    let team = hex::encode(
        setup::team()
            .value
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("team"))?
            .as_bytes(),
    );
    let channel = hex::encode(channel_id.as_bytes());
    let subject = format!("{tenant}.teams.v1.channel.{project}.{team}.{channel}.events");
    let stream = js.get_stream(format!("TEAM_CHANNEL_{tenant}")).await?;
    Ok(stream.get_last_raw_message_by_subject(&subject).await?.sequence)
}

fn prepare(expected_revision: u64) -> PrepareChannelRotationRequest {
    PrepareChannelRotationRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(expected_revision),
        successor_channel_id: Some(NEXT.into()),
    }
}

fn rotate(expected_revision: u64, successor_revision: u64) -> RotateChannelRequest {
    RotateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(expected_revision),
        successor_channel_id: Some(NEXT.into()),
        successor_revision: Some(successor_revision),
    }
}

async fn create_successor(app: &Router, admin: &Operator) -> Result<()> {
    let request = CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(NEXT.into()),
    };
    invoke(app, admin, "CreateChannel", &request, StatusCode::OK).await?;
    Ok(())
}

#[tokio::test]
async fn signed_legacy_full_channel_recovers_rotation_and_agent_exit_across_host_replacement() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;

    let channel_id = read().channel_id.ok_or_else(|| anyhow::anyhow!("source channel"))?;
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
    invoke(
        &app,
        &admin,
        "CreateChannel",
        &CreateChannelRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: read().channel_id,
        },
        StatusCode::OK,
    )
    .await?;
    let join = JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(1),
    };
    invoke(&app, &member, "JoinChannel", &join, StatusCode::OK).await?;

    broker.rpc("remy").await?.enroll(&enrollment("remy", "one")).await?;
    let agent = broker.channels("remy").await?;

    agent
        .join_channel(&JoinChannelRequest {
            expected_revision: Some(2),
            ..join
        })
        .await?;
    let question = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(3),
        request_id: Some("check".into()),
        text: Some("Ready?".into()),
        mentions: vec![],
        reply_to: None,
    };
    invoke(&app, &member, "PostToChannel", &question, StatusCode::OK).await?;
    agent
        .post_to_channel(&PostToChannelRequest {
            expected_revision: Some(4),
            request_id: Some("response".into()),
            text: Some("Ready".into()),
            ..question
        })
        .await?;
    let advance = |revision, cursor| AdvanceReaderCursorRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(revision),
        cursor: Some(cursor),
    };
    agent.advance_reader_cursor(&advance(5, 4)).await?;
    let store = seed_full_channel(&setup.js, &channel_id).await?;
    let frozen_tip = ordinary_subject_tip(&setup.js, &channel_id).await?;
    create_successor(&app, &admin).await?;
    let full = CHANNEL_HISTORY_LIMIT.get();
    assert_eq!(listed(&app, &member).await?.channels[1].unread_posts, Some(2));
    assert_eq!(agent.list_channels(&list()).await?.channels[1].unread_posts, Some(1));
    let first = page(&app, &member).await?;
    assert_eq!(first.posts[0].text.as_deref(), Some("Ready?"));
    invoke(&app, &member, "RotateChannel", &rotate(full, 1), StatusCode::FORBIDDEN).await?;
    invoke(
        &app,
        &member,
        "PrepareChannelRotation",
        &prepare(full),
        StatusCode::FORBIDDEN,
    )
    .await?;

    let prepared = PrepareChannelRotationResponse::decode_from_slice(
        &invoke(&app, &admin, "PrepareChannelRotation", &prepare(full), StatusCode::OK).await?,
    )?;
    assert_eq!((prepared.revision, prepared.successor_revision), (Some(full), Some(1)));
    // Prepare must not mutate the frozen source or require a join slot.
    let before = page(&app, &admin).await?;
    assert_eq!(
        (
            before.revision,
            before.archived,
            before.joined,
            before.successor_channel_id.as_deref()
        ),
        (Some(full), Some(false), Some(false), None)
    );
    assert_eq!(before.recovery_available, Some(true));

    invoke(
        &app,
        &admin,
        "RotateChannel",
        &rotate(
            prepared.revision.ok_or_else(|| anyhow::anyhow!("prepared revision"))?,
            prepared
                .successor_revision
                .ok_or_else(|| anyhow::anyhow!("prepared successor revision"))?,
        ),
        StatusCode::OK,
    )
    .await?;

    let source = page(&app, &admin).await?;
    assert_eq!(
        (
            source.revision,
            source.archived,
            source.joined,
            source.successor_channel_id.as_deref(),
            source.recovery_available
        ),
        (Some(full + 1), Some(true), Some(false), Some(NEXT), Some(true))
    );
    assert_eq!(ordinary_subject_tip(&setup.js, &channel_id).await?, frozen_tip);

    let agent_view = agent.read_channel(&read()).await?;
    assert_eq!(agent_view.revision, Some(full + 1));
    assert_eq!(agent_view.joined, Some(true));
    assert_eq!(agent_view.archived, Some(true));
    assert_eq!(agent_view.successor_channel_id.as_deref(), Some(NEXT));
    assert_eq!(agent_view.recovery_available, Some(true));
    assert_eq!(agent_view.posts[0].text.as_deref(), Some("Ready"));

    let leave = LeaveChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(full + 1),
    };
    assert_eq!(agent.leave_channel(&leave).await?.revision, Some(full + 2));
    assert_eq!(ordinary_subject_tip(&setup.js, &channel_id).await?, frozen_tip);

    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(agent);
    drop(app);
    drop(host);

    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let app = admin.router(&setup, &host);
    let agent = broker.channels("remy").await?;

    let retired = agent.read_channel(&read()).await?;
    assert_eq!(
        (
            retired.revision,
            retired.joined,
            retired.archived,
            retired.cursor,
            retired.successor_channel_id.as_deref(),
            retired.recovery_available
        ),
        (Some(full + 2), Some(false), Some(true), None, Some(NEXT), Some(true))
    );
    assert!(retired.posts.is_empty());
    assert_eq!(retired.post_capacity, None);
    let directory = agent.list_channels(&list()).await?;
    assert_eq!(
        directory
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
            (Some(NEXT), Some(false), Some(false), None),
            (Some(channel_id.as_str()), Some(false), Some(true), None),
        ]
    );

    let rejoin = JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: read().channel_id,
        expected_revision: Some(full + 2),
    };
    assert!(agent.join_channel(&rejoin).await.is_err());
    invoke(&app, &admin, "JoinChannel", &rejoin, StatusCode::CONFLICT).await?;

    assert_eq!(listed(&app, &member).await?.channels[1].unread_posts, Some(2));
    let next = ReadChannelRequest {
        after_revision: first.posts[0].revision,
        ..read()
    };
    let last =
        ReadChannelResponse::decode_from_slice(&invoke(&app, &member, "ReadChannel", &next, StatusCode::OK).await?)?;
    assert_eq!(last.posts, agent_view.posts);
    invoke(
        &app,
        &member,
        "AdvanceReaderCursor",
        &advance(full + 2, 5),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(listed(&app, &member).await?.channels[1].unread_posts, Some(0));
    let exit = LeaveChannelRequest {
        expected_revision: Some(full + 3),
        ..leave
    };
    setup.roles.delete(&member.key).await?;
    invoke(&app, &member, "LeaveChannel", &exit, StatusCode::FORBIDDEN).await?;
    setup
        .roles
        .put(&member.key, ProjectRole::Member.as_str().into())
        .await?;
    invoke(&app, &member, "LeaveChannel", &exit, StatusCode::OK).await?;
    assert_eq!(page(&app, &member).await?.joined, Some(false));
    let (base, events) = store.history(&stream(&channel_id)?).await?;
    assert_eq!(events.len() as u64, CHANNEL_HISTORY_LIMIT.get());
    assert_eq!(ordinary_subject_tip(&setup.js, &channel_id).await?, frozen_tip);
    assert!(base.snapshot().members.is_empty());
    assert_eq!(base.snapshot().revision, Some(full + 4));
    assert_eq!(base.snapshot().cursors.get(&remy()?), None);
    assert_eq!(base.successor_channel_id(), Some(NEXT));

    channels.stop().await.map_err(|_| anyhow::anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
