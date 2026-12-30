mod acp_tests;
mod packaged_tests;
mod run_post_tests;

use super::*;
use crate::console::constants::CHANNEL;
use anyhow::{anyhow, ensure};
use trogon_team_nats::{SessionToolGrantPublisher, ToolOperationInventory};
use trogon_team_rpc::ExactToolExecutionOwner;
use trogonai_proto::teams::{
    CreateChannelRequest, DecideSessionToolPermissionResponse, GetSessionToolPermissionRequest,
    GetSessionToolPermissionResponse, JoinChannelRequest, PostToChannelRequest, ReadChannelRequest,
    RequestSessionToolPermissionResponse,
};

const TOOL_CALL: &str = "tool-call-channel-1";
const OPERATION_NAME: &str = "post_to_channel";
const OPERATION_BYTES: &[u8] = b"post_to_channel";
const FIXTURE_TEXT: &str = "fixture channel note after signed approval";
const FIXTURE_REQUEST_ID: &str = "tool-post-1";
const CHANNEL_ID: &str = "tool-post";

fn read_channel() -> ReadChannelRequest {
    ReadChannelRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        channel_id: Some(CHANNEL_ID.into()),
        limit: Some(8),
        after_revision: None,
    }
}

async fn channel_invoke(
    app: &Router,
    operator: &Operator,
    method: &str,
    body: &impl Message,
    expected: StatusCode,
) -> Result<Vec<u8>> {
    let path = format!("{CHANNEL}{method}");
    invoke(app, operator, &path, body, expected).await
}

#[tokio::test]
async fn signed_approval_dispatches_one_encoded_channel_post_over_tls() -> Result<()> {
    let broker = Broker::tool_reviewer().await?;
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

    let turn = reserve_turn(&broker, host.as_ref(), "tool-permission-channel-1").await?;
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
    let (handoff, owner) = provision_owner(
        &setup,
        &turn,
        TOOL_CALL,
        OPERATION_NAME,
        OPERATION_BYTES.to_vec(),
        argument_bytes.clone(),
    )
    .await?;

    let exercise = async {
        let worker = broker.tool_client("remy").await?;
        let dispatches = std::sync::atomic::AtomicUsize::new(0);
        let dispatch = |operation: Vec<u8>, arguments: Vec<u8>| {
            let channels = &remy_channels;
            dispatches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move {
                ensure!(operation == OPERATION_BYTES, "unexpected operation identity");
                let decoded = PostToChannelRequest::decode_from_slice(&arguments)?;
                channels
                    .post_to_channel(&decoded)
                    .await
                    .map_err(|_| anyhow!("channel post failed"))
            }
        };
        let waiting = owner.execute(&worker, dispatch);
        tokio::pin!(waiting);

        // Wait until the owner has opened a pending permission, then prove no post yet.
        let review = review_post(
            &host,
            &handoff,
            &quinn_channels,
            &grants,
            &operator,
            &app,
            "approve_once",
        );
        let (_, posted) = tokio::try_join!(review, &mut waiting)?;
        assert_eq!(posted.revision, Some(4));

        let observed = quinn_channels.read_channel(&read_channel()).await?;
        assert_eq!(observed.posts.len(), 1);
        assert_eq!(observed.posts[0].text.as_deref(), Some(FIXTURE_TEXT));
        assert_eq!(observed.posts[0].sender.as_deref(), Some("agent:remy"));
        assert_eq!(observed.posts[0].message_id, posted.message_id);
        assert_eq!(remy_channels.read_channel(&read_channel()).await?.posts, observed.posts);

        // Retry cannot dispatch again; the independent reader still sees one post.
        let retry = ExactToolExecutionOwner::register(
            ToolOperationInventory::open(&setup.js).await?,
            handoff.operation.clone(),
            OPERATION_BYTES.to_vec(),
            argument_bytes.clone(),
        )
        .await?;
        assert!(retry.execute(&worker, dispatch).await.is_err());
        assert_eq!(dispatches.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(quinn_channels.read_channel(&read_channel()).await?.posts.len(), 1);

        let consumed = RequestSessionToolPermissionResponse::decode_from_slice(
            &host
                .worker_tool_permission(&handoff.owner, "RequestSessionToolPermission", &request(&handoff))
                .await?,
        )?
        .permission;
        assert_eq!(consumed.state.as_deref(), Some("consumed"));

        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(30), exercise) => result??,
        lost = maintain_attachment(&broker, &handoff) => lost?,
    }
    tool_server.stop().await.map_err(|_| anyhow!("stop tool permissions"))?;
    channels.stop().await.map_err(|_| anyhow!("stop channels"))?;
    server.stop().await.map_err(|_| anyhow!("stop peer"))?;
    Ok(())
}

async fn review_post(
    host: &Host,
    handoff: &ReservedHandoff,
    quinn_channels: &trogon_team_rpc::ChannelRpcClient,
    grants: &SessionToolGrantPublisher,
    operator: &Operator,
    app: &Router,
    decision: &str,
) -> Result<()> {
    let pending = loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let probe = host
            .worker_tool_permission(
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
            .await;
        match probe {
            Err(TeamServiceError::NotFound) => continue,
            Err(error) => return Err(error.into()),
            Ok(bytes) => break GetSessionToolPermissionResponse::decode_from_slice(&bytes)?.permission,
        }
    };
    assert_eq!(pending.state.as_deref(), Some("pending"));
    assert_eq!(pending.operation_name.as_deref(), Some(OPERATION_NAME));
    assert!(pending.decision.is_none());
    let empty = quinn_channels.read_channel(&read_channel()).await?;
    assert!(empty.posts.is_empty(), "pending approval must not post");

    let _receipt = issue_grant(grants, &handoff.operation, operator).await?;
    let decided = DecideSessionToolPermissionResponse::decode_from_slice(
        &invoke(app, operator, DECIDE, &decide(&pending, decision), StatusCode::OK).await?,
    )?
    .permission;
    assert_eq!(
        decided.state.as_deref(),
        Some(if decision == "deny" { "denied" } else { "approved" })
    );
    assert_eq!(decided.decision.as_deref(), Some(decision));

    Ok(())
}
