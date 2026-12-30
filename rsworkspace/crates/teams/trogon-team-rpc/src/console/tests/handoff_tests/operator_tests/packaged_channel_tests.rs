use super::channel_tests::{invoke as console, listed};
use super::run_command as invoke;
use super::*;
use anyhow::{anyhow, ensure};
use serde::Deserialize;
use std::process::Output;
use tokio::process::Command;

const CHANNEL_ID: &str = "release";
const PERSON_NOTE: &str = "Can we retry?";
const AGENT_REPLY: &str = "Retry released";

#[derive(Debug, Deserialize, PartialEq)]
struct ChannelPost {
    revision: Option<u64>,
    message_id: Option<String>,
    sender: Option<String>,
    text: Option<String>,
    reply_to: Option<String>,
    mentions: Vec<String>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct ChannelPage {
    revision: Option<u64>,
    successor_channel_id: Option<String>,
    post_capacity: Option<String>,
    joined: Option<bool>,
    archived: Option<bool>,
    cursor: Option<u64>,
    #[serde(default)]
    posts: Vec<ChannelPost>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct ChannelRevision {
    revision: Option<u64>,
    #[serde(default)]
    message_id: Option<String>,
}

fn page(output: &Output) -> Result<ChannelPage> {
    ensure!(output.status.success(), "packaged team-channel exited unsuccessfully");
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn receipt(output: &Output) -> Result<ChannelRevision> {
    ensure!(output.status.success(), "packaged team-channel exited unsuccessfully");
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn unread(broker: &Broker, caller: &str) -> Result<u64> {
    let mut command = broker
        .channel_process(caller)?
        .ok_or_else(|| anyhow!("missing packaged team-channel"))?;
    command.arg("list");
    let output = invoke(command, None).await?;
    ensure!(output.status.success(), "packaged team-channel list failed");
    let directory: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let row = &directory["channels"][0];
    ensure!(row["channel_id"] == CHANNEL_ID, "missing channel");
    row["unread_posts"]
        .as_u64()
        .ok_or_else(|| anyhow!("missing unread count"))
}

#[tokio::test]
async fn packaged_agents_keep_independent_cursors_across_host_replacement() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(_) = broker.channel_process("remy")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let channel = |caller| -> Result<Command> {
        let mut command = broker
            .channel_process(caller)?
            .ok_or_else(|| anyhow!("missing packaged team-channel"))?;
        command.args(["--channel", CHANNEL_ID]);
        Ok(command)
    };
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
        channel_id: Some(CHANNEL_ID.into()),
    };
    console(&app, &operator, "CreateChannel", &create, StatusCode::OK).await?;
    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        expected_revision: Some(revision),
    };
    console(&app, &operator, "JoinChannel", &join(1), StatusCode::OK).await?;

    for name in ["remy", "quinn"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
    }

    let mut remy = channel("remy")?;
    remy.args(["join", "--revision", "2"]);
    assert_eq!(receipt(&invoke(remy, None).await?)?.revision, Some(3));

    let mut quinn = channel("quinn")?;
    quinn.args(["join", "--revision", "3"]);
    assert_eq!(receipt(&invoke(quinn, None).await?)?.revision, Some(4));

    let person = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        expected_revision: Some(4),
        request_id: Some("review".into()),
        text: Some(PERSON_NOTE.into()),
        mentions: vec!["agent:remy".into()],
        reply_to: None,
    };
    let accepted = console(&app, &operator, "PostToChannel", &person, StatusCode::OK).await?;
    let person_post = PostToChannelResponse::decode_from_slice(&accepted)?;
    let person_revision = person_post
        .revision
        .ok_or_else(|| anyhow!("missing person post revision"))?;
    let person_id = person_post
        .message_id
        .clone()
        .ok_or_else(|| anyhow!("missing person message id"))?;

    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "8"]);
    let before = page(&invoke(remy, None).await?)?;
    assert_eq!(before.joined, Some(true));
    assert_eq!(before.posts.len(), 1);
    assert_eq!(before.posts[0].message_id.as_deref(), Some(person_id.as_str()));
    assert_eq!(before.posts[0].text.as_deref(), Some(PERSON_NOTE));
    assert_eq!(before.posts[0].mentions, ["agent:remy"]);
    let channel_revision = before
        .revision
        .ok_or_else(|| anyhow!("missing channel revision"))?
        .to_string();

    let post = |mut command: Command| {
        command.args([
            "post",
            "--revision",
            &channel_revision,
            "--request-id",
            "review-1",
            "--reply-to",
            &person_id,
        ]);
        command
    };
    let remy = post(channel("remy")?);
    let first = receipt(&invoke(remy, Some(AGENT_REPLY)).await?)?;
    let remy = post(channel("remy")?);
    let retried = receipt(&invoke(remy, Some(AGENT_REPLY)).await?)?;
    assert_eq!(retried, first);
    assert_ne!(first.message_id.as_deref(), Some(person_id.as_str()));
    assert_eq!(first.revision, Some(6));
    let reply_id = first
        .message_id
        .clone()
        .ok_or_else(|| anyhow!("missing reply message id"))?;

    let mut remy = channel("remy")?;
    remy.args(["mark-read", "--revision", "6", "--cursor", &person_revision.to_string()]);
    assert_eq!(receipt(&invoke(remy, None).await?)?.revision, Some(7));

    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(2));
    assert_eq!(unread(&broker, "remy").await?, 1);
    assert_eq!(unread(&broker, "quinn").await?, 2);

    channels.stop().await.map_err(|_| anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow!("stop peers"))?;
    drop(app);
    drop(host);

    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);

    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "8"]);
    let remy_view = page(&invoke(remy, None).await?)?;
    assert_eq!(remy_view.cursor, Some(person_revision));
    assert_eq!(remy_view.posts.len(), 1);
    assert_eq!(remy_view.posts[0].message_id.as_deref(), Some(reply_id.as_str()));
    assert_eq!(remy_view.posts[0].sender.as_deref(), Some("agent:remy"));
    assert_eq!(remy_view.posts[0].text.as_deref(), Some(AGENT_REPLY));
    assert_eq!(remy_view.posts[0].reply_to.as_deref(), Some(person_id.as_str()));

    let mut quinn = channel("quinn")?;
    quinn.args(["read", "--limit", "8"]);
    let quinn_view = page(&invoke(quinn, None).await?)?;
    assert_eq!(quinn_view.posts.len(), 2);
    assert_eq!(quinn_view.posts[0].message_id.as_deref(), Some(person_id.as_str()));
    assert_eq!(quinn_view.posts[1].message_id.as_deref(), Some(reply_id.as_str()));
    assert!(quinn_view.cursor.is_none_or(|cursor| cursor < person_revision));

    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(2));
    assert_eq!(unread(&broker, "remy").await?, 1);
    assert_eq!(unread(&broker, "quinn").await?, 2);

    setup.remove_remy().await?;
    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "8"]);
    ensure!(
        !invoke(remy, None).await?.status.success(),
        "revoked member still read the channel"
    );
    let mut remy = channel("remy")?;
    remy.args([
        "post",
        "--revision",
        "7",
        "--request-id",
        "review-2",
        "--reply-to",
        &reply_id,
    ]);
    ensure!(
        !invoke(remy, Some("late")).await?.status.success(),
        "revoked member still posted"
    );

    let mut quinn = channel("quinn")?;
    quinn.args(["read", "--limit", "8"]);
    assert_eq!(page(&invoke(quinn, None).await?)?.posts, quinn_view.posts);

    let visible = ReadChannelResponse::decode_from_slice(
        &console(
            &app,
            &operator,
            "ReadChannel",
            &ReadChannelRequest {
                project_id: setup::project().into(),
                team_id: setup::team().into(),
                channel_id: Some(CHANNEL_ID.into()),
                limit: Some(8),
                after_revision: None,
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    assert_eq!(visible.posts.len(), 2);
    assert_eq!(visible.posts[1].text.as_deref(), Some(AGENT_REPLY));

    let successor = CreateChannelRequest {
        channel_id: Some("release-next".into()),
        ..create
    };
    console(&app, &operator, "CreateChannel", &successor, StatusCode::OK).await?;
    let rotation = RotateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        expected_revision: visible.revision,
        successor_channel_id: successor.channel_id,
        successor_revision: Some(1),
    };
    console(&app, &operator, "RotateChannel", &rotation, StatusCode::OK).await?;
    let mut quinn = channel("quinn")?;
    quinn.args(["read", "--limit", "8"]);
    let rotated = page(&invoke(quinn, None).await?)?;
    assert_eq!(rotated.successor_channel_id, rotation.successor_channel_id);
    assert_eq!(rotated.archived, Some(true));
    assert_eq!(rotated.posts, quinn_view.posts);
    assert_eq!(rotated.cursor, quinn_view.cursor);
    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "8"]);
    let denied = invoke(remy, None).await?;
    ensure!(
        !denied.status.success() && denied.stdout.is_empty(),
        "revoked reader saw rotation"
    );

    channels.stop().await.map_err(|_| anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn packaged_agents_page_unread_posts_across_host_replacement() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(_) = broker.channel_process("remy")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let channel = |caller| -> Result<Command> {
        let mut command = broker
            .channel_process(caller)?
            .ok_or_else(|| anyhow!("missing packaged team-channel"))?;
        command.args(["--channel", CHANNEL_ID]);
        Ok(command)
    };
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
        channel_id: Some(CHANNEL_ID.into()),
    };
    console(&app, &operator, "CreateChannel", &create, StatusCode::OK).await?;
    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        expected_revision: Some(revision),
    };
    console(&app, &operator, "JoinChannel", &join(1), StatusCode::OK).await?;
    broker.rpc("remy").await?.enroll(&enrollment("remy", "one")).await?;
    let mut remy = channel("remy")?;
    remy.args(["join", "--revision", "2"]);
    assert_eq!(receipt(&invoke(remy, None).await?)?.revision, Some(3));

    for (expected, request_id, text) in [(3, "one", "first"), (4, "two", "second"), (5, "three", "third")] {
        let post = PostToChannelRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            channel_id: Some(CHANNEL_ID.into()),
            expected_revision: Some(expected),
            request_id: Some(request_id.into()),
            text: Some(text.into()),
            ..Default::default()
        };
        console(&app, &operator, "PostToChannel", &post, StatusCode::OK).await?;
    }

    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(3));
    assert_eq!(unread(&broker, "remy").await?, 3);

    let read = |after_revision| ReadChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        limit: Some(1),
        after_revision,
    };
    let operator_first = ReadChannelResponse::decode_from_slice(
        &console(&app, &operator, "ReadChannel", &read(None), StatusCode::OK).await?,
    )?;
    assert_eq!(operator_first.cursor, Some(2));
    assert_eq!(operator_first.posts.len(), 1);
    assert_eq!(operator_first.posts[0].text.as_deref(), Some("first"));
    let first_revision = operator_first.posts[0]
        .revision
        .ok_or_else(|| anyhow!("missing first post revision"))?;
    let operator_second = ReadChannelResponse::decode_from_slice(
        &console(
            &app,
            &operator,
            "ReadChannel",
            &read(Some(first_revision)),
            StatusCode::OK,
        )
        .await?,
    )?;
    assert_eq!(operator_second.cursor, Some(2));
    assert_eq!(operator_second.posts.len(), 1);
    assert_eq!(operator_second.posts[0].text.as_deref(), Some("second"));
    let second_revision = operator_second.posts[0]
        .revision
        .ok_or_else(|| anyhow!("missing second post revision"))?;

    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "1"]);
    let remy_first = page(&invoke(remy, None).await?)?;
    assert_eq!(remy_first.post_capacity.as_deref(), Some("available"));
    assert_eq!(remy_first.cursor, Some(3));
    assert_eq!(remy_first.posts.len(), 1);
    assert_eq!(remy_first.posts[0].text.as_deref(), Some("first"));
    assert_eq!(remy_first.posts[0].revision, Some(first_revision));
    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "1", "--after-revision", &first_revision.to_string()]);
    let remy_second = page(&invoke(remy, None).await?)?;
    assert_eq!(remy_second.cursor, Some(3));
    assert_eq!(remy_second.posts.len(), 1);
    assert_eq!(remy_second.posts[0].text.as_deref(), Some("second"));
    assert_eq!(remy_second.posts[0].revision, Some(second_revision));

    channels.stop().await.map_err(|_| anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow!("stop peers"))?;
    drop(app);
    drop(host);

    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);

    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "1", "--after-revision", &second_revision.to_string()]);
    let remy_third = page(&invoke(remy, None).await?)?;
    assert_eq!(remy_third.post_capacity, remy_first.post_capacity);
    assert_eq!(remy_third.cursor, Some(3));
    assert_eq!(remy_third.posts.len(), 1);
    assert_eq!(remy_third.posts[0].text.as_deref(), Some("third"));
    let third_revision = remy_third.posts[0]
        .revision
        .ok_or_else(|| anyhow!("missing third post revision"))?;
    let channel_revision = remy_third.revision.ok_or_else(|| anyhow!("missing channel revision"))?;
    let operator_third = ReadChannelResponse::decode_from_slice(
        &console(
            &app,
            &operator,
            "ReadChannel",
            &read(Some(second_revision)),
            StatusCode::OK,
        )
        .await?,
    )?;
    assert_eq!(operator_third.cursor, Some(2));
    assert_eq!(operator_third.posts.len(), 1);
    assert_eq!(operator_third.posts[0].text.as_deref(), Some("third"));
    assert_eq!(operator_third.posts[0].revision, Some(third_revision));

    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "1"]);
    let still_first = page(&invoke(remy, None).await?)?;
    assert_eq!(still_first.cursor, Some(3));
    assert_eq!(still_first.posts[0].text.as_deref(), Some("first"));
    assert_eq!(
        ReadChannelResponse::decode_from_slice(
            &console(&app, &operator, "ReadChannel", &read(None), StatusCode::OK).await?,
        )?
        .posts[0]
            .text
            .as_deref(),
        Some("first")
    );

    let mut remy = channel("remy")?;
    remy.args([
        "mark-read",
        "--revision",
        &channel_revision.to_string(),
        "--cursor",
        &third_revision.to_string(),
    ]);
    assert_eq!(
        receipt(&invoke(remy, None).await?)?.revision,
        Some(channel_revision + 1)
    );
    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "1"]);
    let caught_up = page(&invoke(remy, None).await?)?;
    assert_eq!(caught_up.cursor, Some(third_revision));
    assert!(caught_up.posts.is_empty());

    assert_eq!(listed(&app, &operator).await?.channels[0].unread_posts, Some(3));
    assert_eq!(unread(&broker, "remy").await?, 0);

    setup.remove_remy().await?;
    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "1", "--after-revision", &third_revision.to_string()]);
    ensure!(
        !invoke(remy, None).await?.status.success(),
        "revoked member still continued unread paging"
    );
    let mut remy = channel("remy")?;
    remy.args(["read", "--limit", "1"]);
    ensure!(
        !invoke(remy, None).await?.status.success(),
        "revoked member still read the channel"
    );
    assert_eq!(
        ReadChannelResponse::decode_from_slice(
            &console(&app, &operator, "ReadChannel", &read(None), StatusCode::OK).await?,
        )?
        .posts[0]
            .text
            .as_deref(),
        Some("first")
    );

    channels.stop().await.map_err(|_| anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow!("stop peers"))?;
    Ok(())
}
