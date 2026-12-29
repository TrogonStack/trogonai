use super::*;
use anyhow::{anyhow, ensure};
use serde::Deserialize;
use std::process::Output;
use tokio::process::Command;
use trogon_team_nats::{SessionToolGrantPublisher, ToolOperationInventory};
use trogonai_proto::teams::{
    CreateChannelRequest, GetSessionToolPermissionRequest, JoinChannelRequest, PostToChannelRequest,
};

#[derive(Debug, Deserialize)]
struct ChannelRevision {
    revision: Option<u64>,
    #[serde(default)]
    message_id: Option<String>,
}

fn receipt(output: &Output) -> Result<ChannelRevision> {
    ensure!(output.status.success(), "packaged approved-post exited unsuccessfully");
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn approved_post(
    broker: &Broker,
    operation_id: &str,
    operation_revision: u64,
    caller: &str,
    account: &str,
) -> Result<Command> {
    let mut command = broker
        .channel_process(caller)?
        .ok_or_else(|| anyhow!("missing packaged team-channel"))?;
    command.args([
        "--channel",
        CHANNEL_ID,
        "approved-post",
        "--operation-id",
        operation_id,
        "--operation-revision",
        &operation_revision.to_string(),
        "--broker-account",
        account,
        "--revision",
        "3",
        "--request-id",
        FIXTURE_REQUEST_ID,
    ]);
    Ok(command)
}

#[tokio::test]
async fn packaged_approved_post_uses_restricted_operations_reader() -> Result<()> {
    let broker = Broker::tool_reviewer().await?;
    let Some(packaged) = broker.channel_process("remy")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.tool_permission_host().await?;
    let grants = SessionToolGrantPublisher::open(&setup.js, setup::tenant()).await?;
    let server = host.register(&service).await?;
    let channels = host.register_channels(&service).await?;
    let tool_server = host.register_tool_permissions(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    assert_eq!(
        operator.activity(&setup, &host).await?.session_tool_permissions_enabled,
        Some(true)
    );
    let app = operator.router(&setup, &host);

    let create = CreateChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
    };
    channel_invoke(&app, &operator, "CreateChannel", &create, StatusCode::OK).await?;

    let turn = reserve_turn(&broker, host.as_ref(), "tool-permission-packaged-1").await?;
    let remy_channels = broker.channels("remy").await?;
    let quinn_channels = broker.channels("quinn").await?;
    let join = |revision| JoinChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        expected_revision: Some(revision),
    };
    assert_eq!(remy_channels.join_channel(&join(1)).await?.revision, Some(2));
    assert_eq!(quinn_channels.join_channel(&join(2)).await?.revision, Some(3));

    let post = PostToChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        expected_revision: Some(3),
        request_id: Some(FIXTURE_REQUEST_ID.into()),
        text: Some(FIXTURE_TEXT.into()),
        mentions: vec![],
        reply_to: None,
    };
    let argument_bytes = post.encode_to_vec();
    let (handoff, _owner) = provision_owner(
        &setup,
        &turn,
        TOOL_CALL,
        OPERATION_NAME,
        OPERATION_BYTES.to_vec(),
        argument_bytes.clone(),
    )
    .await?;
    let (record, operation_revision) = ToolOperationInventory::open(&setup.js)
        .await?
        .resolve(&handoff.operation_id)
        .await?;

    // A registration owner can reproduce the exact record without either worker identity.
    let mut offline = Command::new(packaged.as_std().get_program());
    offline.env_clear().kill_on_drop(true).args([
        "--tenant",
        "demo",
        "--project",
        "shop",
        "--team",
        "checkout",
        "--channel",
        CHANNEL_ID,
        "post-digests",
        "--revision",
        "3",
        "--request-id",
        FIXTURE_REQUEST_ID,
    ]);
    let digests = run_command(offline, Some(FIXTURE_TEXT)).await?;
    ensure!(digests.status.success(), "offline registration failed");
    assert!(digests.stderr.is_empty());
    let report: serde_json::Value = serde_json::from_slice(&digests.stdout)?;
    assert_eq!(report.as_object().unwrap().len(), 3);
    assert_eq!(report["operation_name"], record.operation_name);
    assert_eq!(report["operation_digest"], record.operation_digest);
    assert_eq!(report["arguments_digest"], record.arguments_digest);

    // A stale revision or changed stdin must fail before the permission request.
    let exercise = async {
        for (revision, text, caller, account) in [
            (operation_revision + 1, FIXTURE_TEXT, "remy", "demo-broker"),
            (operation_revision, FIXTURE_TEXT, "quinn", "demo-broker"),
            (operation_revision, FIXTURE_TEXT, "remy", "other-broker"),
            (
                operation_revision,
                "changed fixture text before request",
                "remy",
                "demo-broker",
            ),
        ] {
            let refused = run_command(
                approved_post(&broker, &handoff.operation_id, revision, caller, account)?,
                Some(text),
            )
            .await?;
            assert!(
                !refused.status.success(),
                "mismatched post must be refused before the permission request"
            );
            assert!(
                matches!(
                    host.worker_tool_permission(
                        &handoff.owner,
                        "GetSessionToolPermission",
                        &GetSessionToolPermissionRequest {
                            peer_id: handoff.peer_id.clone(),
                            connector_id: handoff.connector_id.clone(),
                            generation: handoff.generation,
                            ..get(&handoff.id, &handoff.operation_id)
                        }
                        .encode_to_vec(),
                    )
                    .await,
                    Err(TeamServiceError::NotFound)
                ),
                "mismatched post must not open a permission"
            );
            assert!(
                quinn_channels.read_channel(&read_channel()).await?.posts.is_empty(),
                "mismatched post must not post"
            );
        }
        // The signed decision is specific to the call, even for identical bytes.
        let (denied, _) = provision_owner(
            &setup,
            &turn,
            "denied-channel-post",
            OPERATION_NAME,
            OPERATION_BYTES.to_vec(),
            argument_bytes,
        )
        .await?;
        assert_ne!(denied.operation_id, handoff.operation_id);
        let (_, denied_revision) = ToolOperationInventory::open(&setup.js)
            .await?
            .resolve(&denied.operation_id)
            .await?;
        let refusal = run_command(
            approved_post(&broker, &denied.operation_id, denied_revision, "remy", "demo-broker")?,
            Some(FIXTURE_TEXT),
        );
        let review = review_post(&host, &denied, &quinn_channels, &grants, &operator, &app, "deny");
        let (refused, _) = tokio::try_join!(refusal, review)?;
        assert!(!refused.status.success());
        let denied_view = RequestSessionToolPermissionResponse::decode_from_slice(
            &host
                .worker_tool_permission(&denied.owner, "RequestSessionToolPermission", &request(&denied))
                .await?,
        )?
        .permission;
        assert_eq!(denied_view.state.as_deref(), Some("denied"));
        assert!(quinn_channels.read_channel(&read_channel()).await?.posts.is_empty());

        let waiting = async {
            let output = run_command(
                approved_post(
                    &broker,
                    &handoff.operation_id,
                    operation_revision,
                    "remy",
                    "demo-broker",
                )?,
                Some(FIXTURE_TEXT),
            )
            .await?;
            receipt(&output)
        };
        let review = review_post(
            &host,
            &handoff,
            &quinn_channels,
            &grants,
            &operator,
            &app,
            "approve_once",
        );
        let (posted, _) = tokio::try_join!(waiting, review)?;

        assert_eq!(posted.revision, Some(4));

        let observed = quinn_channels.read_channel(&read_channel()).await?;
        assert_eq!(observed.posts.len(), 1);
        assert_eq!(observed.posts[0].text.as_deref(), Some(FIXTURE_TEXT));
        assert_eq!(observed.posts[0].sender.as_deref(), Some("agent:remy"));
        assert_eq!(observed.posts[0].message_id, posted.message_id);
        assert_eq!(remy_channels.read_channel(&read_channel()).await?.posts, observed.posts);

        // Retry cannot post again; Quinn still sees one message.
        let retry = run_command(
            approved_post(
                &broker,
                &handoff.operation_id,
                operation_revision,
                "remy",
                "demo-broker",
            )?,
            Some(FIXTURE_TEXT),
        )
        .await?;
        assert!(!retry.status.success(), "retry must not dispatch again");
        assert_eq!(quinn_channels.read_channel(&read_channel()).await?.posts.len(), 1);

        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(45), exercise) => result??,
        lost = maintain_attachment(&broker, &handoff) => lost?,
    }
    tool_server.stop().await.map_err(|_| anyhow!("stop tool permissions"))?;
    channels.stop().await.map_err(|_| anyhow!("stop channels"))?;
    server.stop().await.map_err(|_| anyhow!("stop peer"))?;
    Ok(())
}
