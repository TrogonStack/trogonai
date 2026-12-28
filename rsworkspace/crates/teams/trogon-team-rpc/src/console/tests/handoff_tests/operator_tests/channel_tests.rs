use super::*;
use crate::console::constants::CHANNEL;

async fn invoke(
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
    }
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
