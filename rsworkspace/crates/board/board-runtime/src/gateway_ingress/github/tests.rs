use board_domain::gateway_ingress::{GatewayIntegration, ProviderLocation};
use trogonai_proto::board::threads::v1::{
    __buffa::oneof::{attachment::Source, git_hub_user_attachment_ref::Container, provider_file_ref::Kind},
    Attachment, AttachmentAvailability, GitHubUserAttachmentRef, ProviderSource,
};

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

fn with_body(name: &str, pointer: &str, body: &str) -> Vec<u8> {
    let mut payload: serde_json::Value = serde_json::from_slice(&fixture(name)).unwrap();
    *payload.pointer_mut(pointer).unwrap() = serde_json::Value::from(body);
    serde_json::to_vec(&payload).unwrap()
}

const LINKING_BODY: &str = "See https://github.com/acme/platform/issues/17, \
https://github.com/acme/platform/pull/17#issuecomment-555001, \
https://github.com/Acme/Platform/pull/17/files#discussion_r777, \
https://github.com/acme/platform/pull/17#pullrequestreview-888 and \
https://github.com/other/repo/issues/3. Again https://github.com/acme/platform/issues/17.";

#[tokio::test]
async fn links_into_the_repository_name_board_threads_and_messages() {
    let commands = translate(
        "issue_comment",
        with_body("issue_comment_created", "/comment/body", LINKING_BODY),
    )
    .await;
    let links = &import(&commands[0]).links;
    let urls: Vec<&str> = links.iter().map(|link| link.url.as_str()).collect();
    assert_eq!(
        urls,
        vec![
            "https://github.com/acme/platform/issues/17",
            "https://github.com/acme/platform/pull/17#issuecomment-555001",
            "https://github.com/Acme/Platform/pull/17/files#discussion_r777",
            "https://github.com/acme/platform/pull/17#pullrequestreview-888",
            "https://github.com/other/repo/issues/3",
        ],
        "repeated links are kept once"
    );
    let issue = "github:acme:repository:987654321:issue:17".to_owned();
    let pull = "github:acme:repository:987654321:pull:17".to_owned();
    let root = links[0].target.as_ref().unwrap();
    assert_eq!(
        root.threads,
        vec![issue, pull.clone()],
        "an issue URL can name a pull request"
    );
    assert_eq!(root.message, GitHubTarget::Root);
    for (link, kind, id) in [
        (&links[1], "comment", "555001"),
        (&links[2], "review-comment", "777"),
        (&links[3], "review", "888"),
    ] {
        let target = link.target.as_ref().unwrap();
        assert_eq!(target.threads, vec![pull.clone()]);
        assert_eq!(
            target.message,
            GitHubTarget::Reply {
                message: format!("github:acme:{kind}:987654321:{id}")
            }
        );
    }
    assert_eq!(links[4].target, None, "another repository has no known Board thread");
}

/// The provider source of a provider attachment.
fn provider(attachment: &Attachment) -> &ProviderSource {
    let Some(Source::Provider(source)) = &attachment.source else {
        panic!("expected a provider attachment: {attachment:?}");
    };
    assert_eq!(
        attachment.availability,
        Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into())
    );
    source
}

fn user_attachment(attachment: &Attachment) -> &GitHubUserAttachmentRef {
    match &provider(attachment).r#ref.as_option().expect("provider file ref").kind {
        Some(Kind::GithubUserAttachment(file)) => file,
        other => panic!("expected a user attachment ref: {other:?}"),
    }
}

#[tokio::test]
async fn issue_body_assets_become_pending_attachment_references() {
    let body = "<img width=\"400\" alt=\"Failing page\" src=\"https://github.com/user-attachments/assets/asset-0f1e2d3c\" />\n\
![](https://github.com/user-attachments/assets/asset-1a2b3c4d)\n\
Again https://github.com/user-attachments/assets/asset-0f1e2d3c";
    let commands = translate("issues", with_body("issues_opened", "/issue/body", body)).await;
    let files = &import(&commands[0]).files;
    assert_eq!(files.len(), 2, "an asset repeated in the body is kept once");
    let first = user_attachment(&files[0]);
    assert_eq!(first.installation_id, Some(12345));
    assert_eq!(first.repository_id, 987654321);
    assert_eq!(first.asset_uuid, "asset-0f1e2d3c");
    assert_eq!(first.container, Some(Container::IssueNumber(17)));
    assert_eq!(files[0].name, "Failing page", "an image is named by its alt text");
    assert_eq!(files[0].content_type, "application/octet-stream");
    assert_eq!(files[0].size, 0);
    assert_eq!(
        provider(&files[0])
            .location
            .as_option()
            .map(|location| location.url.as_str()),
        Some("https://github.com/user-attachments/assets/asset-0f1e2d3c")
    );
    assert_eq!(user_attachment(&files[1]).asset_uuid, "asset-1a2b3c4d");
    assert_eq!(
        files[1].name, "asset-1a2b3c4d",
        "an unlabeled asset falls back to its id"
    );
    assert_ne!(files[0].id, files[1].id);
    assert!(files.iter().all(crate::connector_import::valid_provider_attachment));
}

#[tokio::test]
async fn comment_assets_name_the_comment_that_holds_them() {
    let body = "Repro: ![trace](https://github.com/user-attachments/assets/asset-0f1e2d3c)";
    let commands = translate(
        "issue_comment",
        with_body("issue_comment_created", "/comment/body", body),
    )
    .await;
    let files = &import(&commands[0]).files;
    assert_eq!(files.len(), 1);
    assert_eq!(user_attachment(&files[0]).container, Some(Container::CommentId(555001)));
    assert_eq!(files[0].name, "trace");
}

#[tokio::test]
async fn release_assets_of_the_same_repository_become_references() {
    let body = "Build: [platform.tar.gz](https://api.github.com/repos/acme/platform/releases/assets/4401)\n\
Upstream: https://api.github.com/repos/other/repo/releases/assets/4402\n\
Download page: https://github.com/acme/platform/releases/download/v1.0.0/platform.tar.gz";
    let commands = translate("issues", with_body("issues_opened", "/issue/body", body)).await;
    let files = &import(&commands[0]).files;
    assert_eq!(
        files.len(),
        1,
        "another repository's asset and a download URL without an asset id name nothing"
    );
    let Some(Kind::GithubReleaseAsset(asset)) = &provider(&files[0]).r#ref.as_option().expect("ref").kind else {
        panic!("expected a release asset ref: {:?}", files[0]);
    };
    assert_eq!(asset.installation_id, Some(12345));
    assert_eq!(asset.repository_id, 987654321);
    assert_eq!(asset.asset_id, 4401);
    assert_eq!(files[0].name, "platform.tar.gz");
    assert!(crate::connector_import::valid_provider_attachment(&files[0]));
}

#[tokio::test]
async fn a_retried_delivery_keeps_the_same_attachment_ids() {
    let body = "![](https://github.com/user-attachments/assets/asset-1a2b3c4d)";
    let first = translate("issues", with_body("issues_opened", "/issue/body", body)).await;
    let again = translate("issues", with_body("issues_opened", "/issue/body", body)).await;
    assert_eq!(import(&first[0]).files, import(&again[0]).files);
}

#[tokio::test]
async fn imports_show_the_author_avatar() {
    let commands = translate("issue_comment", fixture("issue_comment_created")).await;
    let actor = import(&commands[0]).actor.connector_actor();
    assert_eq!(
        actor.profile.as_option().and_then(|profile| profile.avatar.as_deref()),
        Some("https://avatars.githubusercontent.com/u/303?v=4")
    );

    let mut payload: serde_json::Value = serde_json::from_slice(&fixture("issue_comment_created")).unwrap();
    payload["comment"]["user"]["avatar_url"] = serde_json::Value::from("http://example.com/avatar.png");
    let commands = translate("issue_comment", serde_json::to_vec(&payload).unwrap()).await;
    let actor = import(&commands[0]).actor.connector_actor();
    assert_eq!(
        actor.profile.as_option().and_then(|profile| profile.avatar.as_deref()),
        None,
        "only HTTPS avatars are shown"
    );
}

#[tokio::test]
async fn edits_restate_the_links_of_the_new_body() {
    for (event, name, pointer) in [
        ("issues", "issues_edited", "/issue/body"),
        ("pull_request", "pull_request_edited", "/pull_request/body"),
        ("issue_comment", "issue_comment_edited", "/comment/body"),
        (
            "pull_request_review_comment",
            "pull_request_review_comment_edited",
            "/comment/body",
        ),
    ] {
        let commands = translate(event, with_body(name, pointer, LINKING_BODY)).await;
        assert_eq!(commands.len(), 2, "{name}");
        assert!(
            matches!(&change(&commands[0]).action, GitHubChangeAction::Edit { .. }),
            "{name}"
        );
        assert_eq!(change(&commands[0]).target, change(&commands[1]).target, "{name}");
        let GitHubChangeAction::Links { links } = &change(&commands[1]).action else {
            panic!("expected links for {name}");
        };
        assert_eq!(links.len(), 5, "{name}");
    }
}
