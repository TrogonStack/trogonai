#![allow(clippy::expect_used, clippy::panic)]
use agent_client_protocol::v1::schema::{
    ContentChunk, PermissionOption, PermissionOptionKind, RequestPermissionRequest, SessionUpdate, TextContent,
    ToolCallUpdate, ToolCallUpdateFields,
};

use super::*;

#[tokio::test]
async fn never_auto_approves_tools() {
    let client = TurnClient::new("session-a");
    let options = vec![
        PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
        PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
    ];
    let response = client
        .request_permission(RequestPermissionRequest::new(
            "session-a",
            ToolCallUpdate::new("tool-1", ToolCallUpdateFields::new()),
            options,
        ))
        .await
        .expect("permission answer");
    match response.outcome {
        RequestPermissionOutcome::Selected(selected) => {
            assert_eq!(selected.option_id.0.as_ref(), "reject");
        }
        other => panic!("expected reject, got {other:?}"),
    }
}

#[tokio::test]
async fn collects_only_the_bound_session_text() {
    let client = TurnClient::new("session-a");
    client.begin_turn();
    client
        .session_notification(SessionNotification::new(
            "session-b",
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new("other")))),
        ))
        .await
        .expect("other session");
    client
        .session_notification(SessionNotification::new(
            "session-a",
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new("hello")))),
        ))
        .await
        .expect("bound session");
    assert_eq!(client.take_text(), "hello");
}

#[tokio::test]
async fn rejects_the_entire_reply_after_overflow() {
    let client = TurnClient::new("session-a");
    client.begin_turn();
    for part in ["x".repeat(MAX_MESSAGE_BYTES), "y".into(), "suffix".into()] {
        client
            .session_notification(SessionNotification::new(
                "session-a",
                SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(part))),
            ))
            .await
            .expect("chunk");
    }
    assert!(client.take_text().is_empty());
}
