use super::*;
use agent_client_protocol::v1::schema::{ContentChunk, TextContent};

fn options() -> Vec<PermissionOption> {
    vec![
        PermissionOption::new("always", "Always allow", PermissionOptionKind::AllowAlways),
        PermissionOption::new("once", "Allow once", PermissionOptionKind::AllowOnce),
        PermissionOption::new("no", "Reject", PermissionOptionKind::RejectOnce),
    ]
}

fn picked(outcome: RequestPermissionOutcome) -> Option<String> {
    match outcome {
        RequestPermissionOutcome::Selected(selected) => Some(selected.option_id.to_string()),
        _ => None,
    }
}

#[test]
fn deny_picks_a_reject_option_and_allow_picks_allow_once_first() {
    assert_eq!(picked(PermissionPolicy::Deny.choose(&options())).as_deref(), Some("no"));
    assert_eq!(
        picked(PermissionPolicy::Allow.choose(&options())).as_deref(),
        Some("once")
    );
}

#[test]
fn a_policy_with_no_matching_option_cancels_the_request() {
    let allow_only = vec![PermissionOption::new("yes", "Allow", PermissionOptionKind::AllowOnce)];
    assert_eq!(picked(PermissionPolicy::Deny.choose(&allow_only)), None);
    let always_only = vec![PermissionOption::new(
        "all",
        "Always",
        PermissionOptionKind::AllowAlways,
    )];
    assert_eq!(
        picked(PermissionPolicy::Allow.choose(&always_only)).as_deref(),
        Some("all")
    );
}

fn chunk(session: &str, text: &str) -> SessionNotification {
    SessionNotification::new(
        session.to_owned(),
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(text)))),
    )
}

#[tokio::test]
async fn text_is_kept_per_session_and_forgotten_once_taken() {
    let client = TaskClient::new(PermissionPolicy::Deny);
    client.open("a");
    client.open("b");
    client.session_notification(chunk("a", "Hello, ")).await.unwrap();
    client.session_notification(chunk("b", "other")).await.unwrap();
    client.session_notification(chunk("a", "world")).await.unwrap();
    assert_eq!(client.take_text("a"), "Hello, world");
    assert_eq!(client.take_text("a"), "");
    assert_eq!(client.take_text("b"), "other");
}

#[tokio::test]
async fn text_for_a_session_that_is_not_open_is_dropped() {
    let client = TaskClient::new(PermissionPolicy::Deny);
    client
        .session_notification(chunk("late", "after the cancel"))
        .await
        .unwrap();
    assert_eq!(client.take_text("late"), "");
    assert!(client.texts.lock().unwrap().is_empty());
}
