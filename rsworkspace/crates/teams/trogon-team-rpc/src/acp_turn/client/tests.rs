#![allow(clippy::expect_used, clippy::panic)]
use agent_client_protocol::v1::schema::{
    ContentChunk, CreateElicitationRequest, ElicitationAcceptAction, ElicitationAction, ElicitationContentValue,
    ElicitationFormMode, ElicitationSchema, ElicitationSessionScope, PermissionOption, PermissionOptionKind,
    RequestPermissionRequest, SessionUpdate, StringPropertySchema, TextContent, ToolCallUpdate, ToolCallUpdateFields,
};
use serde_json::Value;

use super::super::constants::{
    FOCUS_VALUES, META_POST_NONCE, META_REVIEW_NONCE, POST_FIELD, POST_MESSAGE, POST_VALUES, REVIEW_FIELD,
    REVIEW_MESSAGE,
};
use super::*;

fn post_request(session: &str, nonce: &str) -> CreateElicitationRequest {
    let property = StringPropertySchema::new().enum_values(POST_VALUES.map(str::to_owned).to_vec());
    let schema = ElicitationSchema::new().property(POST_FIELD, property, true);
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(session.to_owned()), schema);
    let mut meta = serde_json::Map::new();
    meta.insert(META_POST_NONCE.to_owned(), Value::String(nonce.to_owned()));
    CreateElicitationRequest::new(mode, POST_MESSAGE).meta(meta)
}

fn review_request(session: &str, nonce: &str) -> CreateElicitationRequest {
    let property = StringPropertySchema::new().enum_values(FOCUS_VALUES.map(str::to_owned).to_vec());
    let schema = ElicitationSchema::new().property(REVIEW_FIELD, property, true);
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(session.to_owned()), schema);
    let mut meta = serde_json::Map::new();
    meta.insert(META_REVIEW_NONCE.to_owned(), Value::String(nonce.to_owned()));
    CreateElicitationRequest::new(mode, REVIEW_MESSAGE).meta(meta)
}

fn tool_call(id: impl Into<String>) -> ToolCallUpdate {
    ToolCallUpdate::new(id.into(), ToolCallUpdateFields::new())
}

async fn ask(
    client: &TurnClient,
    session: impl Into<String>,
    options: Vec<PermissionOption>,
) -> RequestPermissionOutcome {
    client
        .request_permission(RequestPermissionRequest::new(
            session.into(),
            tool_call("tool-1"),
            options,
        ))
        .await
        .expect("permission answer")
        .outcome
}

fn selected_id(outcome: &RequestPermissionOutcome) -> Option<&str> {
    match outcome {
        RequestPermissionOutcome::Selected(selected) => Some(selected.option_id.0.as_ref()),
        RequestPermissionOutcome::Cancelled => None,
        _ => None,
    }
}

#[tokio::test]
async fn post_window_answers_only_its_closed_form() {
    let client = TurnClient::new("session-a");
    let mut window = client.post.open();
    let form = post_request("session-a", &window.nonce);
    let review = review_request("session-a", &window.nonce);
    assert!(client.elicitation_create(review).await.is_err());
    let operator = async {
        let reply = (&mut window.requested).await.expect("claim");
        reply.send(true).expect("answer");
    };
    let (answer, ()) = tokio::join!(client.elicitation_create(form.clone()), operator);
    match answer.expect("post accept").action {
        ElicitationAction::Accept(ElicitationAcceptAction {
            content: Some(content), ..
        }) => {
            assert_eq!(
                content.get(POST_FIELD),
                Some(&ElicitationContentValue::String("posted".into()))
            );
        }
        other => panic!("unexpected post answer: {other:?}"),
    }
    assert!(client.elicitation_create(form).await.is_err());
}

#[tokio::test]
async fn review_window_is_not_shared_with_post() {
    let client = TurnClient::new("session-a");
    let mut review_window = client.review.open();
    let post = post_request("session-a", &review_window.nonce);
    assert!(client.elicitation_create(post).await.is_err());
    let form = review_request("session-a", &review_window.nonce);
    let operator = async {
        let reply = (&mut review_window.requested).await.expect("claim");
        reply.send(None).expect("decline");
    };
    let (answer, ()) = tokio::join!(client.elicitation_create(form), operator);
    assert!(matches!(
        answer.expect("review decline").action,
        ElicitationAction::Decline
    ));
}

#[tokio::test]
async fn never_auto_approves_tools() {
    let client = TurnClient::new("session-a");
    let outcome = ask(
        &client,
        "session-a",
        vec![
            PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
            PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
        ],
    )
    .await;
    assert_eq!(selected_id(&outcome), Some("reject"));
}

#[tokio::test]
async fn selects_reject_once_despite_misleading_allow_labels() {
    let client = TurnClient::new("session-a");
    let outcome = ask(
        &client,
        "session-a",
        vec![
            PermissionOption::new("approve", "Reject forever", PermissionOptionKind::AllowAlways),
            PermissionOption::new("deny", "Allow once", PermissionOptionKind::RejectOnce),
        ],
    )
    .await;
    assert_eq!(selected_id(&outcome), Some("deny"));
}

#[tokio::test]
async fn cancels_when_no_reject_once_option_exists() {
    let client = TurnClient::new("session-a");
    let outcome = ask(
        &client,
        "session-a",
        vec![
            PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
            PermissionOption::new("always", "Always", PermissionOptionKind::AllowAlways),
        ],
    )
    .await;
    assert!(matches!(outcome, RequestPermissionOutcome::Cancelled));
}

#[tokio::test]
async fn cancels_mismatched_session_instead_of_selecting_allow() {
    let client = TurnClient::new("session-a");
    let outcome = ask(
        &client,
        "session-b",
        vec![
            PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
            PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
        ],
    )
    .await;
    assert!(matches!(outcome, RequestPermissionOutcome::Cancelled));
}

#[tokio::test]
async fn cancels_when_reject_option_id_also_labels_an_allow_choice() {
    let client = TurnClient::new("session-a");
    let outcome = ask(
        &client,
        "session-a",
        vec![
            PermissionOption::new("shared", "Allow", PermissionOptionKind::AllowOnce),
            PermissionOption::new("shared", "Reject", PermissionOptionKind::RejectOnce),
        ],
    )
    .await;
    assert!(matches!(outcome, RequestPermissionOutcome::Cancelled));
}

#[tokio::test]
async fn rejects_blank_and_duplicate_rejection_ids() {
    let client = TurnClient::new("session-a");
    for ids in [vec![" "], vec!["shared", "shared"]] {
        let options = ids
            .into_iter()
            .map(|id| PermissionOption::new(id, "Reject", PermissionOptionKind::RejectOnce))
            .collect();
        assert!(matches!(
            ask(&client, "session-a", options).await,
            RequestPermissionOutcome::Cancelled
        ));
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
