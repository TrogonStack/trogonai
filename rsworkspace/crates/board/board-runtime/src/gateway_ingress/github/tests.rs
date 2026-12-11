use board_domain::gateway_ingress::{GatewayIntegration, ProviderLocation};
use trogonai_proto::board::threads::v1::{
    __buffa::oneof::attachment::Source, Attachment, AttachmentAvailability, ProviderSource,
};
use trogonai_proto::files::types_v1alpha1::{__buffa::oneof::provider_file_ref::Kind, GitHubReleaseAssetRef};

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

fn release_asset(attachment: &Attachment) -> &GitHubReleaseAssetRef {
    match &provider(attachment).r#ref.as_option().expect("provider file ref").kind {
        Some(Kind::GithubReleaseAsset(asset)) => asset,
        other => panic!("expected a release asset ref: {other:?}"),
    }
}

const RELEASE_BODY: &str = "Build: [platform.tar.gz](https://api.github.com/repos/acme/platform/releases/assets/4401)\n\
<img alt=\"Screenshot\" src=\"https://api.github.com/repos/Acme/Platform/releases/assets/4403\" />\n\
Upstream: https://api.github.com/repos/other/repo/releases/assets/4402\n\
Download page: https://github.com/acme/platform/releases/download/v1.0.0/platform.tar.gz\n\
Again https://api.github.com/repos/acme/platform/releases/assets/4401";

#[tokio::test]
async fn release_assets_of_the_same_repository_become_references() {
    let commands = translate("issues", with_body("issues_opened", "/issue/body", RELEASE_BODY)).await;
    let files = &import(&commands[0]).files;
    assert_eq!(
        files.len(),
        2,
        "another repository's asset, a download URL without an asset id and a repeat name nothing new"
    );
    let asset = release_asset(&files[0]);
    assert_eq!(asset.installation_id, 12345);
    assert_eq!(asset.repository_id, 987654321);
    assert_eq!(asset.asset_id, 4401);
    assert_eq!((asset.owner.as_str(), asset.repo.as_str()), ("acme", "platform"));
    assert_eq!(files[0].name, "platform.tar.gz", "a link is named by its label");
    assert_eq!(files[0].content_type, "application/octet-stream");
    assert_eq!(files[0].size, 0);
    assert_eq!(
        provider(&files[0])
            .location
            .as_option()
            .map(|location| location.download_url.as_str()),
        Some("https://api.github.com/repos/acme/platform/releases/assets/4401")
    );
    assert_eq!(release_asset(&files[1]).asset_id, 4403);
    assert_eq!(
        (
            release_asset(&files[1]).owner.as_str(),
            release_asset(&files[1]).repo.as_str()
        ),
        ("acme", "platform"),
        "the reference names the repository as the webhook spells it"
    );
    assert_eq!(files[1].name, "Screenshot", "an image is named by its alt text");
    assert_ne!(files[0].id, files[1].id);
    assert!(files.iter().all(crate::connector_import::valid_provider_attachment));
}

#[tokio::test]
async fn comment_release_assets_become_references() {
    let body = "Repro build: https://api.github.com/repos/acme/platform/releases/assets/4401";
    let commands = translate(
        "issue_comment",
        with_body("issue_comment_created", "/comment/body", body),
    )
    .await;
    let files = &import(&commands[0]).files;
    assert_eq!(files.len(), 1);
    assert_eq!(release_asset(&files[0]).asset_id, 4401);
    assert_eq!(files[0].name, "4401", "an unlabeled asset falls back to its id");
}

#[tokio::test]
async fn user_attachments_are_not_recorded() {
    let body = "![trace](https://github.com/user-attachments/assets/asset-0f1e2d3c)\n\
https://github.com/user-attachments/files/4405/trace.log";
    let commands = translate("issues", with_body("issues_opened", "/issue/body", body)).await;
    assert!(
        import(&commands[0]).files.is_empty(),
        "a Files provider reference cannot name a body upload, which has no API to fetch it by"
    );
}

#[tokio::test]
async fn a_webhook_without_an_installation_records_no_release_assets() {
    let mut payload: serde_json::Value =
        serde_json::from_slice(&with_body("issues_opened", "/issue/body", RELEASE_BODY)).unwrap();
    payload.as_object_mut().unwrap().remove("installation");
    let commands = translate("issues", serde_json::to_vec(&payload).unwrap()).await;
    assert!(import(&commands[0]).files.is_empty());
}

#[tokio::test]
async fn a_retried_delivery_keeps_the_same_attachment_ids() {
    let first = translate("issues", with_body("issues_opened", "/issue/body", RELEASE_BODY)).await;
    let again = translate("issues", with_body("issues_opened", "/issue/body", RELEASE_BODY)).await;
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
