use board_domain::gateway_ingress::{GatewayIntegration, ProviderLocation};

use super::types::{GitHubChangeAction, GitHubTarget};
use super::{GitHubCommand, GitHubTranslator};
use crate::gateway_ingress::{GatewayDelivery, GatewayDeliveryId, GatewayFailureKind, GatewayTranslator};

fn delivery(event: &str, delivery_id: &str, payload: Vec<u8>) -> GatewayDelivery {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("X-GitHub-Event", event);
    GatewayDelivery {
        integration: GatewayIntegration::new("github", "acme").unwrap(),
        delivery_id: GatewayDeliveryId::new(delivery_id).unwrap(),
        subject: format!("github-acme.{event}"),
        headers,
        payload,
        stream_sequence: 1,
        delivery_count: 1,
    }
}

async fn translate(event: &str, payload: Vec<u8>) -> Vec<super::GitHubCommand> {
    GitHubTranslator
        .translate(&delivery(event, "delivery-1", payload))
        .await
        .unwrap()
        .into_iter()
        .map(|translated| {
            assert_eq!(
                translated.location,
                ProviderLocation::github_repository(987654321).unwrap()
            );
            translated.command
        })
        .collect()
}

fn fixture(name: &str) -> Vec<u8> {
    match name {
        "issues_opened" => include_bytes!("fixtures/issues_opened.json").to_vec(),
        "issues_edited" => include_bytes!("fixtures/issues_edited.json").to_vec(),
        "issues_labeled" => include_bytes!("fixtures/issues_labeled.json").to_vec(),
        "issues_closed" => include_bytes!("fixtures/issues_closed.json").to_vec(),
        "issues_deleted" => include_bytes!("fixtures/issues_deleted.json").to_vec(),
        "pull_request_opened" => include_bytes!("fixtures/pull_request_opened.json").to_vec(),
        "pull_request_edited" => include_bytes!("fixtures/pull_request_edited.json").to_vec(),
        "pull_request_labeled" => include_bytes!("fixtures/pull_request_labeled.json").to_vec(),
        "pull_request_synchronize" => include_bytes!("fixtures/pull_request_synchronize.json").to_vec(),
        "pull_request_closed_merged" => include_bytes!("fixtures/pull_request_closed_merged.json").to_vec(),
        "pull_request_deleted" => include_bytes!("fixtures/pull_request_deleted.json").to_vec(),
        "issue_comment_created" => include_bytes!("fixtures/issue_comment_created.json").to_vec(),
        "issue_comment_edited" => include_bytes!("fixtures/issue_comment_edited.json").to_vec(),
        "issue_comment_deleted" => include_bytes!("fixtures/issue_comment_deleted.json").to_vec(),
        "pull_request_review_submitted" => include_bytes!("fixtures/pull_request_review_submitted.json").to_vec(),
        "pull_request_review_comment_created" => {
            include_bytes!("fixtures/pull_request_review_comment_created.json").to_vec()
        }
        "pull_request_review_comment_edited" => {
            include_bytes!("fixtures/pull_request_review_comment_edited.json").to_vec()
        }
        "pull_request_review_comment_deleted" => {
            include_bytes!("fixtures/pull_request_review_comment_deleted.json").to_vec()
        }
        "check_suite_requested" => include_bytes!("fixtures/check_suite_requested.json").to_vec(),
        "push" => include_bytes!("fixtures/push.json").to_vec(),
        _ => panic!("unknown fixture {name}"),
    }
}

fn import(command: &GitHubCommand) -> &super::GitHubImport {
    match command {
        GitHubCommand::ImportRoot(import) | GitHubCommand::ImportReply(import) => import,
        _ => panic!("expected import command"),
    }
}

fn change(command: &GitHubCommand) -> &super::GitHubChange {
    match command {
        GitHubCommand::Change(change) => change,
        _ => panic!("expected change command"),
    }
}

#[tokio::test]
async fn issue_opened_becomes_a_connector_root() {
    let commands = translate("issues", fixture("issues_opened")).await;

    assert_eq!(commands.len(), 1);
    let import = import(&commands[0]);
    assert!(matches!(&commands[0], GitHubCommand::ImportRoot(_)));
    assert_eq!(import.external_channel, "github:acme:repository:987654321");
    assert_eq!(import.thread, "github:acme:repository:987654321:issue:17");
    assert_eq!(import.actor.handle(), "github:user:101");
    assert!(import.content.markdown.starts_with("# Gateway drops repository events"));
    assert_eq!(import.labels.get("bug").map(String::as_str), Some("bug"));
    assert_eq!(
        import.labels.get("github.mirror.state").map(String::as_str),
        Some("open")
    );
    assert_eq!(import.version.head_sha, None);
}

#[tokio::test]
async fn issue_edits_labels_close_and_delete_become_connector_changes() {
    let edited = translate("issues", fixture("issues_edited")).await;
    let edited = change(&edited[0]);
    assert!(matches!(&edited.target, GitHubTarget::Root));
    assert!(matches!(&edited.action, GitHubChangeAction::Edit { .. }));

    let labeled = translate("issues", fixture("issues_labeled")).await;
    let labeled = change(&labeled[0]);
    let GitHubChangeAction::Labels { labels, .. } = &labeled.action else {
        panic!("expected labels");
    };
    assert_eq!(labels.get("enhancement").map(String::as_str), Some("enhancement"));

    let closed = translate("issues", fixture("issues_closed")).await;
    let closed = change(&closed[0]);
    let GitHubChangeAction::Labels { labels, .. } = &closed.action else {
        panic!("expected labels");
    };
    assert_eq!(labels.get("github.mirror.state").map(String::as_str), Some("closed"));

    let deleted = translate("issues", fixture("issues_deleted")).await;
    assert!(matches!(&change(&deleted[0]).action, GitHubChangeAction::Delete));
}

#[tokio::test]
async fn pull_request_opened_carries_head_and_state() {
    let commands = translate("pull_request", fixture("pull_request_opened")).await;

    let import = import(&commands[0]);
    assert_eq!(import.thread, "github:acme:repository:987654321:pull:23");
    assert_eq!(
        import.version.head_sha.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    assert_eq!(
        import.labels.get("github.mirror.head").map(String::as_str),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    assert_eq!(
        import.labels.get("github.mirror.state").map(String::as_str),
        Some("open")
    );
}

#[tokio::test]
async fn pull_request_edits_labels_and_delete_become_connector_changes() {
    let edited = translate("pull_request", fixture("pull_request_edited")).await;
    assert!(matches!(&change(&edited[0]).action, GitHubChangeAction::Edit { .. }));

    let labeled = translate("pull_request", fixture("pull_request_labeled")).await;
    let GitHubChangeAction::Labels { labels, .. } = &change(&labeled[0]).action else {
        panic!("expected labels");
    };
    assert_eq!(labels.get("backend").map(String::as_str), Some("backend"));

    let deleted = translate("pull_request", fixture("pull_request_deleted")).await;
    assert!(matches!(&change(&deleted[0]).action, GitHubChangeAction::Delete));
}

#[tokio::test]
async fn pull_request_synchronize_marks_head_changes() {
    let commands = translate("pull_request", fixture("pull_request_synchronize")).await;

    let GitHubChangeAction::Labels { labels, head_change } = &change(&commands[0]).action else {
        panic!("expected labels");
    };
    assert!(head_change);
    assert_eq!(
        labels.get("github.mirror.head").map(String::as_str),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
}

#[tokio::test]
async fn merged_pull_request_close_uses_merged_state_label() {
    let commands = translate("pull_request", fixture("pull_request_closed_merged")).await;

    let GitHubChangeAction::Labels { labels, .. } = &change(&commands[0]).action else {
        panic!("expected labels");
    };
    assert_eq!(labels.get("github.mirror.state").map(String::as_str), Some("merged"));
}

#[tokio::test]
async fn issue_comment_routes_to_pull_request_threads_and_supports_edits_and_deletes() {
    let created = translate("issue_comment", fixture("issue_comment_created")).await;
    let import = import(&created[0]);
    assert_eq!(import.thread, "github:acme:repository:987654321:pull:17");
    assert_eq!(import.message, "github:acme:comment:987654321:555001");

    let edited = translate("issue_comment", fixture("issue_comment_edited")).await;
    let edited = change(&edited[0]);
    assert!(matches!(
        &edited.target,
        GitHubTarget::Reply { message } if message == "github:acme:comment:987654321:555001"
    ));
    assert!(matches!(&edited.action, GitHubChangeAction::Edit { .. }));

    let deleted = translate("issue_comment", fixture("issue_comment_deleted")).await;
    assert!(matches!(&change(&deleted[0]).target, GitHubTarget::Reply { .. }));
    assert!(matches!(&change(&deleted[0]).action, GitHubChangeAction::Delete));
}

#[tokio::test]
async fn submitted_review_becomes_a_reply() {
    let commands = translate("pull_request_review", fixture("pull_request_review_submitted")).await;

    let import = import(&commands[0]);
    assert_eq!(import.thread, "github:acme:repository:987654321:pull:23");
    assert_eq!(import.message, "github:acme:review:987654321:777001");
    assert_eq!(import.actor.handle(), "github:user:404");
}

#[tokio::test]
async fn review_comments_support_create_edit_and_delete() {
    let created = translate(
        "pull_request_review_comment",
        fixture("pull_request_review_comment_created"),
    )
    .await;
    assert_eq!(
        import(&created[0]).message,
        "github:acme:review-comment:987654321:888001"
    );

    let edited = translate(
        "pull_request_review_comment",
        fixture("pull_request_review_comment_edited"),
    )
    .await;
    assert!(matches!(&change(&edited[0]).action, GitHubChangeAction::Edit { .. }));

    let deleted = translate(
        "pull_request_review_comment",
        fixture("pull_request_review_comment_deleted"),
    )
    .await;
    assert!(matches!(&change(&deleted[0]).action, GitHubChangeAction::Delete));
}

#[tokio::test]
async fn ignored_events_and_unsupported_actions_produce_no_commands() {
    assert!(
        translate("check_suite", fixture("check_suite_requested"))
            .await
            .is_empty()
    );
    assert!(translate("push", fixture("push")).await.is_empty());

    let mut value: serde_json::Value = serde_json::from_slice(&fixture("issues_opened")).unwrap();
    value["action"] = "assigned".into();
    assert!(
        translate("issues", serde_json::to_vec(&value).unwrap())
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn unknown_delivery_ids_and_malformed_payloads_are_poison() {
    let unknown = GitHubTranslator
        .translate(&delivery("issues", "unknown", fixture("issues_opened")))
        .await
        .unwrap_err();
    assert_eq!(unknown.kind(), GatewayFailureKind::Poison);

    let malformed = GitHubTranslator
        .translate(&delivery("issues", "delivery-2", b"{".to_vec()))
        .await
        .unwrap_err();
    assert_eq!(malformed.kind(), GatewayFailureKind::Poison);
}
