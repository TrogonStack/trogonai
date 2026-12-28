use super::channel_tests::invoke as console;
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
            },
            StatusCode::OK,
        )
        .await?,
    )?;
    assert_eq!(visible.posts.len(), 2);
    assert_eq!(visible.posts[1].text.as_deref(), Some(AGENT_REPLY));

    channels.stop().await.map_err(|_| anyhow!("stop channels"))?;
    peers.stop().await.map_err(|_| anyhow!("stop peers"))?;
    Ok(())
}
