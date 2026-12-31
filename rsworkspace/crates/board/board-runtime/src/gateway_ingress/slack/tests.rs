use super::content;
use super::payload::{SlackAttachment, SlackMessageEvent, SlackTimestamp};
use super::*;

use std::collections::BTreeSet;
use std::time::Duration;

use async_nats::jetstream;
use board_domain::board::{
    AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorKey, ConnectorSourceBinding,
    ConnectorSourceChange, ConnectorSyncGrant, ExternalChannel, Grant, Grantee, Permission, Principal,
};
use board_domain::gateway_ingress::{GatewayIntegration, ProviderLocation};
use board_domain::thread::{
    ActorProfile, Content, Message, SlackImportOrigin, ThreadAction, ThreadCommand, ThreadState,
};
use tokio::time::{sleep, timeout};
use trogonai_board_threads_proto::threads::v1::{
    __buffa::oneof::attachment::Source, Attachment, AttachmentAvailability, ProviderSource,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::{
    __buffa::oneof::provider_file_ref::Kind, SlackFileRef,
};

use crate::access::Caller;
use crate::connector_identity::root_id;
use crate::gateway_ingress::{
    GatewayCommandContext, GatewayCommandError, GatewayCommandExecutor, GatewayDelivery, GatewayDeliveryId,
    GatewayFailure, GatewayIdentityResolver, GatewayIngress, GatewayIngressConfig, GatewayIngressHandle,
    GatewayStreamBinding, GatewayTranslator, TranslatedCommand, gateway_command_id,
};
use crate::pull_watchers::SyncRegistration;
use crate::test_support::Server;

const BOARD: &str = "brd_01jd0000000000000000000000";
const KEY: &str = "slack-support";
const TEAM: &str = "T0123";
const CHANNEL: &str = "C0123";
const ROOT_TS: &str = "1730000000.000100";
const REPLY_TS: &str = "1730000001.000200";

fn config() -> SlackSourceConfig {
    SlackSourceConfig::new(vec![
        SlackTeamConfig::new(
            "support",
            "T0123",
            "slack-support",
            Some("U0BOT".into()),
            Some("B0BOT".into()),
        )
        .unwrap(),
    ])
    .unwrap()
}

fn delivery(event_type: &str, payload: &[u8]) -> GatewayDelivery {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("X-Slack-Event-Type", event_type);
    headers.insert("X-Slack-Team-Id", "T0123");
    GatewayDelivery {
        integration: GatewayIntegration::new("slack", "support").unwrap(),
        delivery_id: GatewayDeliveryId::new("Ev0123").unwrap(),
        subject: format!("slack-support.event.{event_type}"),
        headers,
        payload: payload.to_vec(),
        stream_sequence: 1,
        delivery_count: 1,
    }
}

async fn translate(event_type: &str, payload: &[u8]) -> Vec<TranslatedCommand<SlackCommand>> {
    SlackTranslator::new(config())
        .translate(&delivery(event_type, payload))
        .await
        .unwrap()
}

#[tokio::test]
async fn translates_new_root_message() {
    let commands = translate("message", include_bytes!("fixtures/message.json")).await;
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0].location,
        ProviderLocation::slack_channel("T0123", "C0123").unwrap()
    );
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(post.key, "slack-support");
    assert_eq!(post.message_ts, "1730000000.000100");
    assert_eq!(post.thread_ts, None);
    assert_eq!(post.actor.id, "U0123");
    assert_eq!(post.text, "hello from Slack");
    assert_eq!(post.source_revision, "1730000000.000100");
}

#[tokio::test]
async fn translates_thread_reply() {
    let commands = translate("message", include_bytes!("fixtures/message_reply.json")).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(post.thread_ts.as_deref(), Some("1730000000.000100"));
    assert_eq!(post.message_ts, "1730000001.000200");
    assert_eq!(post.text, "a threaded reply");
}

#[tokio::test]
async fn translates_message_changed_edit() {
    let commands = translate("message", include_bytes!("fixtures/message_changed.json")).await;
    let SlackCommand::Change(SlackChangeCommand::Edit {
        key,
        message_ts,
        actor,
        text,
        source_revision,
        ..
    }) = &commands[0].command
    else {
        panic!("expected edit");
    };
    assert_eq!(key, "slack-support");
    assert_eq!(message_ts, "1730000000.000100");
    assert_eq!(actor.id, "U0123");
    assert_eq!(text, "edited text");
    assert_eq!(source_revision, "1730000002.000300");
}

#[tokio::test]
async fn translates_message_deleted() {
    let commands = translate("message", include_bytes!("fixtures/message_deleted.json")).await;
    let SlackCommand::Change(SlackChangeCommand::Delete { key, message_ts, actor }) = &commands[0].command else {
        panic!("expected delete");
    };
    assert_eq!(key, "slack-support");
    assert_eq!(message_ts, "1730000000.000100");
    assert_eq!(actor.id, "U0123");
}

#[tokio::test]
async fn translates_reaction_add_and_remove() {
    let added = translate("reaction_added", include_bytes!("fixtures/reaction_added.json")).await;
    let SlackCommand::Change(SlackChangeCommand::React {
        key,
        message_ts,
        actor,
        emoji,
        remove,
    }) = &added[0].command
    else {
        panic!("expected reaction");
    };
    assert_eq!(key, "slack-support");
    assert_eq!(message_ts, "1730000000.000100");
    assert_eq!(actor.id, "U0123");
    assert_eq!(emoji, "thumbs_up");
    assert!(!remove);

    let removed = translate("reaction_removed", include_bytes!("fixtures/reaction_removed.json")).await;
    let SlackCommand::Change(SlackChangeCommand::React { remove, .. }) = &removed[0].command else {
        panic!("expected reaction");
    };
    assert!(remove);
}

#[tokio::test]
async fn ignores_app_mentions_and_non_event_deliveries() {
    assert!(
        translate("app_mention", include_bytes!("fixtures/app_mention.json"))
            .await
            .is_empty()
    );
    assert!(translate("block_actions", b"{}").await.is_empty());
    assert!(translate("app_rate_limited", b"{}").await.is_empty());
}

#[tokio::test]
async fn drops_own_bot_echoes_before_translation() {
    assert!(
        translate("message", include_bytes!("fixtures/bot_echo.json"))
            .await
            .is_empty()
    );
}

fn message_payload(subtype: Option<&str>, text: &str) -> Vec<u8> {
    let mut event = serde_json::json!({
        "type": "message",
        "channel": "C0123",
        "channel_type": "channel",
        "user": "U0123",
        "ts": "1730000008.000900",
        "text": text,
        "event_ts": "1730000008.000900"
    });
    if let Some(subtype) = subtype {
        event["subtype"] = serde_json::Value::from(subtype);
    }
    serde_json::to_vec(&serde_json::json!({
        "type": "event_callback",
        "team_id": "T0123",
        "api_app_id": "A0123",
        "event": event,
        "event_id": "Ev0140",
        "event_time": 1730000008
    }))
    .unwrap()
}

#[tokio::test]
async fn translates_mentions_links_and_files_of_a_post() {
    let commands = translate("message", include_bytes!("fixtures/message_rich.json")).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(
        post.text,
        "@[slack-support:user:U0456] and @[slack-support:user:U0789] see \
         https://example.slack.com/archives/C0123/p1730000000000100 and \
         <https://example.slack.com/archives/C0999/p1730000001000200?thread_ts=1730000000.000900&amp;cid=C0999|this reply>"
    );
    assert_eq!(post.mentions, vec!["U0456".to_owned(), "U0789".to_owned()]);

    assert_eq!(post.links.len(), 2);
    let unfurled = &post.links[0];
    assert_eq!(
        unfurled.url,
        "https://example.slack.com/archives/C0123/p1730000000000100"
    );
    assert_eq!(unfurled.channel, "C0123");
    assert_eq!(unfurled.message_ts, ROOT_TS);
    assert_eq!(unfurled.thread_ts, ROOT_TS);
    let snapshot = unfurled.snapshot.as_ref().expect("unfurl snapshot");
    assert_eq!(snapshot.author, "Sam Example");
    assert_eq!(snapshot.text, "hello from Slack");
    assert_eq!(snapshot.created_at.as_deref(), Some("2024-10-27T03:33:20.000Z"));
    assert_eq!(snapshot.files.len(), 1);
    assert_eq!(snapshot.files[0].name, "notes.txt");
    assert_eq!(
        snapshot.files[0].url.as_deref(),
        Some("https://example.slack.com/files/U0123/F0AAA/notes.txt")
    );
    let reply = &post.links[1];
    assert_eq!(
        reply.url,
        "https://example.slack.com/archives/C0999/p1730000001000200?thread_ts=1730000000.000900&cid=C0999"
    );
    assert_eq!(reply.channel, "C0999");
    assert_eq!(reply.message_ts, "1730000001.000200");
    assert_eq!(reply.thread_ts, "1730000000.000900");
    assert_eq!(reply.snapshot, None);

    assert_eq!(
        post.files.len(),
        1,
        "a tombstoned file and an external file name nothing Slack hosts"
    );
    let file = &post.files[0];
    assert_eq!(file.name, "report.pdf");
    assert_eq!(file.content_type, "application/pdf");
    assert_eq!(file.size, 2048);
    assert_eq!(
        file.availability,
        Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into())
    );
    let (source, slack) = slack_file(file);
    assert_eq!(slack.team_id, TEAM);
    assert_eq!(slack.file_id, "F0123");
    assert_eq!(
        source
            .location
            .as_option()
            .map(|location| location.download_url.as_str()),
        Some("https://files.example.com/files-pri/T0123-F0123/report.pdf")
    );
    let declared = source.declared.as_option().expect("declared file");
    assert_eq!(declared.file_name, "report.pdf");
    assert_eq!(declared.media_type.as_deref(), Some("application/pdf"));
    assert_eq!(declared.declared_size, Some(2048));
}

/// The provider source and Slack file reference of a provider attachment.
fn slack_file(attachment: &Attachment) -> (&ProviderSource, &SlackFileRef) {
    let Some(Source::Provider(source)) = &attachment.source else {
        panic!("expected a provider attachment: {attachment:?}");
    };
    let Some(Kind::SlackFile(slack)) = &source.r#ref.as_option().expect("provider file ref").kind else {
        panic!("expected a Slack file ref: {source:?}");
    };
    (source, slack)
}

#[test]
fn a_file_keeps_the_same_attachment_id_when_translated_again() {
    let payload: serde_json::Value = serde_json::from_slice(include_bytes!("fixtures/message_rich.json")).unwrap();
    let message: SlackMessageEvent = serde_json::from_value(payload["event"].clone()).unwrap();
    let first = content::attachments(TEAM, &message);
    let again = content::attachments(TEAM, &message);
    assert_eq!(first, again);
    assert!(first[0].id.starts_with("att_"));
    assert!(crate::attachments::valid_attachment_id(&first[0].id));
    let other_team = content::attachments("T0999", &message);
    assert_ne!(first[0].id, other_team[0].id, "the id is scoped to the message");
}

#[tokio::test]
async fn a_mention_glued_to_a_word_still_reads_as_a_mention() {
    let commands = translate("message", &message_payload(None, "cc<@U0456> and (<@U0789>)")).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(
        post.text,
        "cc @[slack-support:user:U0456] and (@[slack-support:user:U0789])"
    );
    assert_eq!(post.mentions, vec!["U0456".to_owned(), "U0789".to_owned()]);
    assert_eq!(
        board_domain::thread::mentioned_handles(&post.text).len(),
        2,
        "Board reads both as mentions"
    );
}

#[tokio::test]
async fn mentions_past_the_limit_stay_plain_text() {
    let users: Vec<String> = (0..55).map(|n| format!("U{n:04}")).collect();
    let text = users
        .iter()
        .chain(std::iter::once(&users[0]))
        .map(|user| format!("<@{user}>"))
        .collect::<Vec<_>>()
        .join(" ");
    let commands = translate("message", &message_payload(None, &text)).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(post.mentions, users[..50].to_vec());
    assert!(post.text.contains("@[slack-support:user:U0049]"));
    assert!(post.text.contains(" @U0050 "), "{}", post.text);
    assert!(!post.text.contains("@[slack-support:user:U0050]"));
    assert!(
        post.text.ends_with(" @[slack-support:user:U0000]"),
        "a repeat of a mentioned user stays a mention"
    );
}

#[tokio::test]
async fn text_past_the_limit_after_mention_expansion_is_cut() {
    let text = format!("{} <@U0456>", "a".repeat(9990));
    let commands = translate("message", &message_payload(None, &text)).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(
        post.text,
        format!("{} ", "a".repeat(9990)),
        "the cut never splits a mention"
    );
    assert!(post.mentions.is_empty(), "a mention cut off is not recorded");

    let text = format!("<@U0456> {}", "é".repeat(9980));
    let commands = translate("message", &message_payload(None, &text)).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(post.text.encode_utf16().count(), 10000);
    assert_eq!(post.mentions, vec!["U0456".to_owned()]);
}

#[test]
fn mentions_drop_nul_characters() {
    let (text, users) = content::mentions("slack-support", "a\0b <@U0456>\0");
    assert_eq!(text, "ab @[slack-support:user:U0456]");
    assert_eq!(users, vec!["U0456".to_owned()]);
}

#[test]
fn link_snapshots_drop_nul_characters() {
    let mut payload: serde_json::Value = serde_json::from_slice(include_bytes!("fixtures/message_rich.json")).unwrap();
    let attachment = &mut payload["event"]["attachments"][0];
    attachment["text"] = serde_json::json!("hello\0 from Slack");
    attachment["author_name"] = serde_json::json!("Sam\0 Example");
    attachment["author_subname"] = serde_json::Value::Null;
    attachment["files"][0]["name"] = serde_json::json!("notes\0.txt");
    attachment["files"][0]["title"] = serde_json::Value::Null;
    let message: SlackMessageEvent = serde_json::from_value(payload["event"].clone()).unwrap();
    let links = content::links(message.text.as_deref().unwrap_or_default(), &message.attachments);
    let snapshot = links[0].snapshot.as_ref().expect("unfurl snapshot");
    assert_eq!(snapshot.text, "hello from Slack");
    assert_eq!(snapshot.author, "Sam Example");
    assert_eq!(snapshot.files[0].name, "notes.txt");
}

#[tokio::test]
async fn a_malformed_file_or_attachment_is_skipped() {
    let mut payload: serde_json::Value = serde_json::from_slice(include_bytes!("fixtures/message_rich.json")).unwrap();
    let files = payload["event"]["files"].as_array_mut().unwrap();
    files.push(serde_json::json!({"id": "F0999", "size": "large", "is_external": "no"}));
    files.push(serde_json::json!("not a file"));
    payload["event"]["attachments"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"is_share": "yes", "files": 3}));
    let commands = translate("message", &serde_json::to_vec(&payload).unwrap()).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(post.files.len(), 1, "only the well-formed file Slack hosts");
    assert_eq!(slack_file(&post.files[0]).1.file_id, "F0123");
    assert_eq!(post.links.len(), 2);
}

#[test]
fn a_file_with_an_invalid_id_is_skipped_and_the_rest_kept() {
    let mut payload: serde_json::Value = serde_json::from_slice(include_bytes!("fixtures/message_rich.json")).unwrap();
    let files = payload["event"]["files"].as_array_mut().unwrap();
    let mut nul = files[0].clone();
    nul["id"] = serde_json::Value::from("F0\u{0}BAD");
    let mut spaced = files[0].clone();
    spaced["id"] = serde_json::Value::from("F0 BAD");
    files.insert(0, nul);
    files.insert(1, spaced);
    let message: SlackMessageEvent = serde_json::from_value(payload["event"].clone()).unwrap();
    let attachments = content::attachments(TEAM, &message);
    assert_eq!(attachments.len(), 1, "{attachments:?}");
    assert_eq!(slack_file(&attachments[0]).1.file_id, "F0123");
    assert!(
        attachments
            .iter()
            .all(crate::connector_import::valid_provider_attachment)
    );
}

#[test]
fn a_file_listed_twice_is_one_attachment() {
    let mut payload: serde_json::Value = serde_json::from_slice(include_bytes!("fixtures/message_rich.json")).unwrap();
    let files = payload["event"]["files"].as_array_mut().unwrap();
    let mut again = files[0].clone();
    again["name"] = serde_json::Value::from("copy.pdf");
    files.push(again);
    let message: SlackMessageEvent = serde_json::from_value(payload["event"].clone()).unwrap();
    let attachments = content::attachments(TEAM, &message);
    assert_eq!(attachments.len(), 1, "{attachments:?}");
    assert_eq!(slack_file(&attachments[0]).1.file_id, "F0123");
    assert_eq!(attachments[0].name, "report.pdf", "the first listing wins");
}

#[test]
fn an_unfurl_with_a_numeric_ts_matches_its_permalink() {
    for (ts, permalink) in [
        (serde_json::json!(1730000000), "p1730000000000000"),
        (serde_json::json!(1730000000.0001), "p1730000000000100"),
    ] {
        let attachment: SlackAttachment = serde_json::from_value(serde_json::json!({
            "is_msg_unfurl": true,
            "channel_id": CHANNEL,
            "ts": ts,
            "author_name": "Sam Example",
            "text": "hello from Slack"
        }))
        .unwrap();
        let text = format!("see https://example.slack.com/archives/{CHANNEL}/{permalink}");
        let links = content::links(&text, &[attachment]);
        assert_eq!(links.len(), 1, "{ts}");
        assert_eq!(
            links[0].snapshot.as_ref().map(|snapshot| snapshot.text.as_str()),
            Some("hello from Slack"),
            "{ts} unfurls {permalink}"
        );
    }
}

#[tokio::test]
async fn quotes_a_forward_that_has_no_text_of_its_own() {
    let commands = translate("message", include_bytes!("fixtures/message_forward.json")).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(
        post.text,
        "> **Alex Example**: the original\n> second line\n\nhttps://example.slack.com/archives/C0777/p1729999990000100"
    );
    assert_eq!(post.links.len(), 1);
    assert_eq!(post.links[0].channel, "C0777");
    assert_eq!(post.links[0].message_ts, "1729999990.000100");
    assert_eq!(
        post.links[0].snapshot.as_ref().map(|snapshot| snapshot.author.as_str()),
        Some("Alex Example")
    );
}

#[tokio::test]
async fn posts_a_file_share_with_no_text() {
    let commands = translate("message", include_bytes!("fixtures/message_file_share.json")).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(post.text, "");
    assert_eq!(
        post.files.len(),
        1,
        "a file past the history limit and a file another service hosts name nothing"
    );
    assert_eq!(slack_file(&post.files[0]).1.file_id, "F0789");
    assert_eq!(post.files[0].name, "Screenshot");
    assert_eq!(post.files[0].content_type, "image/png");
    assert_eq!(post.files[0].size, 512);
}

#[tokio::test]
async fn posts_a_me_message() {
    let commands = translate("message", &message_payload(Some("me_message"), "waves at <@U0456>")).await;
    let SlackCommand::Post(post) = &commands[0].command else {
        panic!("expected post");
    };
    assert_eq!(post.text, "waves at @[slack-support:user:U0456]");
    assert_eq!(post.mentions, vec!["U0456".to_owned()]);
}

#[tokio::test]
async fn skips_a_post_with_neither_text_nor_files() {
    assert!(translate("message", &message_payload(None, "  ")).await.is_empty());
}

#[tokio::test]
async fn an_edit_rewrites_mentions_and_restates_links() {
    let payload = serde_json::to_vec(&serde_json::json!({
        "type": "event_callback",
        "team_id": "T0123",
        "event": {
            "type": "message",
            "subtype": "message_changed",
            "channel": "C0123",
            "ts": "1730000009.000100",
            "message": {
                "type": "message",
                "user": "U0123",
                "ts": ROOT_TS,
                "text": "ping <@U0456|sam>",
                "edited": {"user": "U0123", "ts": "1730000009.000000"}
            },
            "previous_message": {"type": "message", "user": "U0123", "ts": ROOT_TS, "text": "ping"}
        },
        "event_id": "Ev0141",
        "event_time": 1730000009
    }))
    .unwrap();
    let commands = translate("message", &payload).await;
    assert_eq!(commands.len(), 2);
    let SlackCommand::Change(SlackChangeCommand::Edit { text, mentions, .. }) = &commands[0].command else {
        panic!("expected edit");
    };
    assert_eq!(text, "ping @[slack-support:user:U0456]");
    assert_eq!(mentions, &vec!["U0456".to_owned()]);
    let SlackCommand::Change(SlackChangeCommand::Links { message_ts, links, .. }) = &commands[1].command else {
        panic!("expected links");
    };
    assert_eq!(message_ts, ROOT_TS);
    assert!(links.is_empty());
}

#[tokio::test]
async fn an_unfurl_only_changes_links() {
    let commands = translate("message", include_bytes!("fixtures/message_changed_unfurl.json")).await;
    assert_eq!(commands.len(), 1, "the text did not change, so nothing is edited");
    let SlackCommand::Change(SlackChangeCommand::Links { message_ts, links, .. }) = &commands[0].command else {
        panic!("expected links");
    };
    assert_eq!(message_ts, "1730000003.000400");
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].message_ts, ROOT_TS);
    assert_eq!(
        links[0].snapshot.as_ref().map(|snapshot| snapshot.text.as_str()),
        Some("hello from Slack")
    );
}

#[tokio::test]
async fn a_change_into_a_tombstone_deletes_the_message() {
    let commands = translate("message", include_bytes!("fixtures/message_changed_tombstone.json")).await;
    assert_eq!(commands.len(), 1);
    let SlackCommand::Change(SlackChangeCommand::Delete { key, message_ts, actor }) = &commands[0].command else {
        panic!("expected delete");
    };
    assert_eq!(key, "slack-support");
    assert_eq!(message_ts, ROOT_TS);
    assert_eq!(actor.id, "U0123", "the author of the deleted message");
}

#[tokio::test]
async fn ignores_reply_bookkeeping() {
    assert!(
        translate("message", &message_payload(Some("message_replied"), "reply"))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn ignores_conversation_membership_notices() {
    for subtype in ["channel_join", "channel_leave", "group_join", "group_leave"] {
        assert!(
            translate(
                "message",
                &message_payload(Some(subtype), "<@U0123> has joined the channel")
            )
            .await
            .is_empty(),
            "{subtype}"
        );
    }
}

#[tokio::test]
async fn ignores_conversation_setting_notices() {
    for subtype in [
        "channel_topic",
        "channel_purpose",
        "channel_name",
        "channel_archive",
        "channel_unarchive",
        "group_topic",
        "group_purpose",
        "group_name",
        "group_archive",
        "group_unarchive",
    ] {
        assert!(
            translate("message", &message_payload(Some(subtype), "set the channel topic"))
                .await
                .is_empty(),
            "{subtype}"
        );
    }
}

#[tokio::test]
async fn ignores_placeholders_for_unreadable_messages() {
    for subtype in ["ekm_access_denied", "tombstone"] {
        assert!(
            translate("message", &message_payload(Some(subtype), "This message was deleted."))
                .await
                .is_empty(),
            "{subtype}"
        );
    }
}

#[tokio::test]
async fn ignores_other_slack_notices() {
    for subtype in [
        "pinned_item",
        "bot_add",
        "channel_convert_to_private",
        "slackbot_response",
    ] {
        assert!(
            translate("message", &message_payload(Some(subtype), "pinned a message"))
                .await
                .is_empty(),
            "{subtype}"
        );
    }
}

#[tokio::test]
async fn posts_bot_messages_and_thread_broadcasts() {
    let commands = translate(
        "message",
        &message_payload(Some("thread_broadcast"), "also sent to channel"),
    )
    .await;
    assert!(matches!(&commands[0].command, SlackCommand::Post(post) if post.text == "also sent to channel"));
}

#[test]
fn slack_timestamps_order_by_instant() {
    let earlier = SlackTimestamp::parse("1730000000.000100").unwrap();
    let later = SlackTimestamp::parse("1730000000.000200").unwrap();
    assert!(earlier < later);
    assert_eq!(SlackTimestamp::parse("1730000000.0001").unwrap(), earlier);
    assert!(SlackTimestamp::parse("not-a-ts").is_none());
}

fn caller(principal: Principal, rights: &[Permission]) -> Caller {
    Caller {
        can_create_board: matches!(principal, Principal::Person(_)),
        access: AccessContext {
            principal,
            github: None,
            groups: BTreeSet::new(),
            role_cap: rights.iter().copied().collect(),
            delegated_cap: None,
        },
        profile: None,
        profile_details: None,
        credential_until: None,
    }
}

fn integration() -> GatewayIntegration {
    GatewayIntegration::new("slack", "support").unwrap()
}

fn location() -> ProviderLocation {
    ProviderLocation::slack_channel(TEAM, CHANNEL).unwrap()
}

async fn fixture(store: &crate::Store) -> anyhow::Result<(Caller, Caller)> {
    fixture_bound_to(store, &format!("{KEY}:{TEAM}:{CHANNEL}")).await
}

async fn fixture_bound_to(store: &crate::Store, external_channel: &str) -> anyhow::Result<(Caller, Caller)> {
    let manager = caller(
        Principal::Person("manager".to_owned().try_into().unwrap()),
        &[Permission::Read, Permission::Post, Permission::Manage],
    );
    let connector = caller(
        Principal::Workload("connector".to_owned().try_into().unwrap()),
        &[Permission::Read, Permission::Post],
    );
    let channel: ChannelPath = "support/slack".parse().unwrap();
    let key = ConnectorKey::try_from(KEY.to_owned()).unwrap();
    let external = ExternalChannel::new(&key, external_channel.to_owned()).unwrap();
    for action in [
        BoardAction::Create {
            name: "Slack fixture".into(),
        },
        BoardAction::CreateChannel { path: channel.clone() },
        BoardAction::Grant(Grant {
            id: "manager".into(),
            pattern: ChannelPattern::Exact(channel.clone()),
            grantee: Grantee::Individual(manager.access.principal.clone()),
            permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
        }),
        BoardAction::Grant(Grant {
            id: "connector".into(),
            pattern: ChannelPattern::Exact(channel.clone()),
            grantee: Grantee::Individual(connector.access.principal.clone()),
            permissions: BTreeSet::from([Permission::Read, Permission::Post]),
        }),
        BoardAction::SetConnectorSync(ConnectorSyncGrant {
            channel: channel.clone(),
            workload_id: "connector".to_owned().try_into().unwrap(),
            key: KEY.into(),
            enabled: true,
        }),
        BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(ConnectorSourceBinding::new(
            channel,
            "connector".to_owned().try_into().unwrap(),
            external,
        ))),
    ] {
        store.mutate_board(BOARD, &manager, action).await?;
    }
    store
        .pull_watchers()
        .await?
        .register_with_sync(
            BOARD,
            &connector.access,
            Default::default(),
            0,
            None,
            vec![SyncRegistration {
                key: KEY.into(),
                platform: "slack".into(),
            }],
        )
        .await?;
    store
        .bind_gateway_location(&manager, integration(), location(), BOARD)
        .await?;
    Ok((manager, connector))
}

async fn import_teamless_root(
    store: &crate::Store,
    connector: &Caller,
    external_thread: &str,
) -> anyhow::Result<String> {
    let channel: ChannelPath = "support/slack".parse().unwrap();
    let profiled = Caller {
        profile: Some(format!("{KEY}:user:U0123")),
        ..connector.clone()
    };
    let thread = root_id(connector, external_thread)?;
    let command = ThreadCommand {
        can_write_locked: false,
        actor_is_workload: true,
        actor_profile: Some(ActorProfile {
            name: "U0123".into(),
            avatar: None,
            workflow_repository: None,
            workflow_repository_id: None,
        }),
        thread_id: thread.clone(),
        actor: profiled.actor(),
        idempotency_key: Some(format!("board.slack.import.{KEY}:teamless-root")),
        action: ThreadAction::ImportSlackRoot {
            channel: channel.as_str().into(),
            content: Content {
                markdown: "teamless root".into(),
                ..Default::default()
            },
            key: KEY.into(),
            origin: SlackImportOrigin {
                channel: format!("{KEY}:{CHANNEL}"),
                thread: external_thread.into(),
                message: ROOT_TS.into(),
            },
            no_sync: false,
        },
    };
    store
        .append_thread_recorded(BOARD, &command, None, Some(&command.actor))
        .await?;
    Ok(thread)
}

#[derive(Clone)]
struct TestIdentity {
    caller: Caller,
}

#[async_trait::async_trait]
impl GatewayIdentityResolver for TestIdentity {
    async fn resolve(&self, _binding: &GatewayStreamBinding, _board: &str) -> Result<Option<Caller>, GatewayFailure> {
        Ok(Some(self.caller.clone()))
    }
}

fn ingress_config() -> GatewayIngressConfig {
    GatewayIngressConfig {
        bindings: vec![GatewayStreamBinding {
            integration: integration(),
            stream_name: "SLACK_support".into(),
            subject_prefix: "slack-support".into(),
            consumer_name: "board-slack-support".into(),
            connector_workload_id: "connector".to_owned().try_into().unwrap(),
            ack_wait: Duration::from_secs(2),
            max_deliver: 3,
            nak_delay: Duration::from_millis(100),
            delivery_id_header: None,
            poison_retention: crate::gateway_ingress::DEFAULT_GATEWAY_POISON_RETENTION,
        }],
    }
}

async fn start_ingress(store: crate::Store, connector: Caller) -> anyhow::Result<GatewayIngressHandle> {
    GatewayIngress::new(
        store,
        ingress_config(),
        SlackTranslator::new(config()),
        SlackExecutor,
        TestIdentity { caller: connector },
    )
    .start()
    .await
}

async fn create_stream(js: &jetstream::Context) -> anyhow::Result<()> {
    js.get_or_create_stream(jetstream::stream::Config {
        name: "SLACK_support".into(),
        subjects: vec!["slack-support.>".into()],
        duplicate_window: Duration::from_secs(1),
        ..Default::default()
    })
    .await?;
    Ok(())
}

async fn publish(js: &jetstream::Context, event_type: &str, delivery_id: &str, payload: &[u8]) -> anyhow::Result<()> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, delivery_id);
    headers.insert("X-Slack-Event-Type", event_type);
    headers.insert("X-Slack-Team-Id", TEAM);
    headers.insert("X-Slack-Payload-Kind", "event");
    js.publish_with_headers(
        format!("slack-support.event.{event_type}"),
        headers,
        payload.to_vec().into(),
    )
    .await?
    .await?;
    Ok(())
}

async fn wait_for<F, Fut>(label: &str, mut condition: F) -> anyhow::Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    timeout(Duration::from_secs(10), async {
        while !condition().await {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for {label}"))?;
    Ok(())
}

async fn wait_for_root(store: &crate::Store, connector: &Caller) -> anyhow::Result<String> {
    let external = format!("{KEY}:{TEAM}:{CHANNEL}:{ROOT_TS}");
    timeout(Duration::from_secs(10), async {
        loop {
            if let Some((thread, _)) = store.find_connector_root(BOARD, connector, &external, None).await? {
                return Ok(thread);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

fn reaction_present(state: &ThreadState, message: &str, content: &str) -> bool {
    state
        .conversation()
        .reactions
        .iter()
        .find(|saved| saved.message_id == message)
        .and_then(|saved| saved.reactions.iter().find(|entry| entry.content == content))
        .and_then(|entry| entry.actors.as_option())
        .is_some_and(|actors| !actors.is_empty())
}

async fn last_sequence(js: &jetstream::Context) -> anyhow::Result<u64> {
    Ok(js
        .get_stream("BOARD_EVENTS")
        .await?
        .get_info()
        .await?
        .state
        .last_sequence)
}

#[tokio::test]
async fn executor_applies_an_edit_to_an_imported_root() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let ingress = start_ingress(store.clone(), connector.clone()).await?;
    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    let thread = wait_for_root(&store, &connector).await?;
    let delivery = delivery("message", include_bytes!("fixtures/message_changed.json"));
    let translated = SlackTranslator::new(config()).translate(&delivery).await?;
    let command = translated.into_iter().next().unwrap().command;
    let result = SlackExecutor
        .execute(
            command,
            GatewayCommandContext {
                store: &store,
                caller: &connector,
                integration: &integration(),
                delivery_id: &GatewayDeliveryId::new("Ev-edit").unwrap(),
                board: BOARD,
                location: &location(),
                command_index: 0,
                command_id: gateway_command_id(&integration(), &GatewayDeliveryId::new("Ev-edit").unwrap(), 0),
            },
        )
        .await;
    assert!(result.is_ok(), "{result:?}");
    let state = store.thread_state(BOARD, &thread).await?;
    assert_eq!(
        state.root().unwrap().content.as_option().unwrap().markdown,
        "edited text"
    );
    ingress.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn redelivery_after_the_duplicate_window_does_not_import_a_root_twice() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let ingress = start_ingress(store.clone(), connector.clone()).await?;

    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    let thread = wait_for_root(&store, &connector).await?;
    let state = store.thread_state(BOARD, &thread).await?;
    assert_eq!(state.messages().count(), 1);
    assert_eq!(
        state.root().unwrap().content.as_option().unwrap().markdown,
        "hello from Slack"
    );

    sleep(Duration::from_millis(1500)).await;
    let before = last_sequence(&js).await?;
    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);
    assert_eq!(store.thread_state(BOARD, &thread).await?.messages().count(), 1);
    ingress.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn redelivered_edits_reactions_and_deletes_do_not_append_twice() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let ingress = start_ingress(store.clone(), connector.clone()).await?;
    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    let thread = wait_for_root(&store, &connector).await?;
    let resolved = store
        .connector_claimed_channel_message(BOARD, &connector, KEY, &format!("{KEY}:{TEAM}:{CHANNEL}"), ROOT_TS)
        .await?;
    assert_eq!(resolved.as_ref().map(|(thread, _)| thread), Some(&thread));
    let root_message = resolved.unwrap().1;
    assert_eq!(
        store
            .thread_state(BOARD, &thread)
            .await?
            .message(&root_message)
            .and_then(|message| message.sync_import.as_option())
            .and_then(|metadata| metadata.origin.as_option())
            .and_then(|origin| origin.context.as_deref()),
        Some(ROOT_TS)
    );

    publish(
        &js,
        "message",
        "Ev-edit",
        include_bytes!("fixtures/message_changed.json"),
    )
    .await?;
    wait_for("edited text", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .ok()
            .and_then(|state| state.root().cloned())
            .and_then(|root| root.content.as_option().cloned())
            .is_some_and(|content| content.markdown == "edited text")
    })
    .await?;
    sleep(Duration::from_millis(1500)).await;
    let before = last_sequence(&js).await?;
    publish(
        &js,
        "message",
        "Ev-edit",
        include_bytes!("fixtures/message_changed.json"),
    )
    .await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);

    let mut stale: serde_json::Value = serde_json::from_slice(include_bytes!("fixtures/message_changed.json"))?;
    stale["event"]["message"]["text"] = "stale text".into();
    stale["event"]["message"]["edited"]["ts"] = "1730000001.000200".into();
    publish(&js, "message", "Ev-edit-stale", &serde_json::to_vec(&stale)?).await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);
    assert_eq!(
        store
            .thread_state(BOARD, &thread)
            .await?
            .root()
            .unwrap()
            .content
            .as_option()
            .unwrap()
            .markdown,
        "edited text"
    );

    publish(
        &js,
        "reaction_added",
        "Ev-react",
        include_bytes!("fixtures/reaction_added.json"),
    )
    .await?;
    let root_message = store.thread_state(BOARD, &thread).await?.root().unwrap().id.clone();
    wait_for("reaction added", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| reaction_present(&state, &root_message, "thumbs_up"))
    })
    .await?;
    sleep(Duration::from_millis(1500)).await;
    let before = last_sequence(&js).await?;
    publish(
        &js,
        "reaction_added",
        "Ev-react",
        include_bytes!("fixtures/reaction_added.json"),
    )
    .await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);

    publish(
        &js,
        "reaction_removed",
        "Ev-unreact",
        include_bytes!("fixtures/reaction_removed.json"),
    )
    .await?;
    wait_for("reaction removed", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| !reaction_present(&state, &root_message, "thumbs_up"))
    })
    .await?;
    sleep(Duration::from_millis(1500)).await;
    let before = last_sequence(&js).await?;
    publish(
        &js,
        "reaction_removed",
        "Ev-unreact",
        include_bytes!("fixtures/reaction_removed.json"),
    )
    .await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);

    publish(
        &js,
        "message",
        "Ev-delete",
        include_bytes!("fixtures/message_deleted.json"),
    )
    .await?;
    wait_for("message deleted", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| state.root().is_some_and(|root| root.is_deleted()))
    })
    .await?;
    sleep(Duration::from_millis(1500)).await;
    let before = last_sequence(&js).await?;
    publish(
        &js,
        "message",
        "Ev-delete",
        include_bytes!("fixtures/message_deleted.json"),
    )
    .await?;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(last_sequence(&js).await?, before);
    ingress.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn reaction_on_a_reply_resolves_through_the_channel_location_alias() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let ingress = start_ingress(store.clone(), connector.clone()).await?;
    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    let thread = wait_for_root(&store, &connector).await?;
    publish(
        &js,
        "message",
        "Ev-reply",
        include_bytes!("fixtures/message_reply.json"),
    )
    .await?;
    wait_for("reply imported", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| state.messages().count() == 2)
    })
    .await?;
    let reply = store
        .thread_state(BOARD, &thread)
        .await?
        .messages()
        .find(|message| {
            message
                .sync_import
                .as_option()
                .and_then(|metadata| metadata.origin.as_option())
                .is_some_and(|origin| origin.message() == REPLY_TS)
        })
        .unwrap()
        .id
        .clone();

    publish(
        &js,
        "reaction_added",
        "Ev-react-reply",
        include_bytes!("fixtures/reaction_reply.json"),
    )
    .await?;
    wait_for("reaction on reply", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| reaction_present(&state, &reply, "party"))
    })
    .await?;
    ingress.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_tombstone_deletes_the_root_and_keeps_its_replies() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let ingress = start_ingress(store.clone(), connector.clone()).await?;
    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    let thread = wait_for_root(&store, &connector).await?;
    publish(
        &js,
        "message",
        "Ev-reply",
        include_bytes!("fixtures/message_reply.json"),
    )
    .await?;
    wait_for("reply imported", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| state.messages().count() == 2)
    })
    .await?;
    publish(
        &js,
        "message",
        "Ev-tombstone",
        include_bytes!("fixtures/message_changed_tombstone.json"),
    )
    .await?;
    wait_for("root deleted", || async {
        store
            .thread_state(BOARD, &thread)
            .await
            .is_ok_and(|state| state.root().is_some_and(|root| root.is_deleted()))
    })
    .await?;
    let state = store.thread_state(BOARD, &thread).await?;
    let root = state.root().unwrap();
    assert!(
        root.content
            .as_option()
            .is_none_or(|content| !content.markdown.contains("hello from Slack")),
        "the original text is gone"
    );
    let reply = state.messages().find(|message| message.id != root.id).unwrap();
    assert!(!reply.is_deleted());
    ingress.shutdown().await?;
    Ok(())
}

async fn execute_once(
    store: &crate::Store,
    connector: &Caller,
    event_type: &str,
    payload: &[u8],
    delivery_id: &str,
) -> Result<(), crate::gateway_ingress::GatewayCommandError> {
    let delivery = delivery(event_type, payload);
    let translated = SlackTranslator::new(config()).translate(&delivery).await.unwrap();
    let command = translated.into_iter().next().unwrap().command;
    let delivery_id = GatewayDeliveryId::new(delivery_id).unwrap();
    SlackExecutor
        .execute(
            command,
            GatewayCommandContext {
                store,
                caller: connector,
                integration: &integration(),
                delivery_id: &delivery_id,
                board: BOARD,
                location: &location(),
                command_index: 0,
                command_id: gateway_command_id(&integration(), &delivery_id, 0),
            },
        )
        .await
}

#[tokio::test]
async fn executor_rejects_a_reply_to_a_root_with_the_teamless_origin() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let teamless = format!("{KEY}:{CHANNEL}:{ROOT_TS}");
    let thread = import_teamless_root(&store, &connector, &teamless).await?;

    let result = execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message_reply.json"),
        "Ev-reply-teamless",
    )
    .await;

    assert!(
        matches!(&result, Err(crate::gateway_ingress::GatewayCommandError::Retry(error))
            if error.to_string() == "Slack reply root has not been imported"),
        "{result:?}"
    );
    assert_eq!(store.thread_state(BOARD, &thread).await?.messages().count(), 1);
    Ok(())
}

#[tokio::test]
async fn executor_rejects_an_edit_to_a_root_with_the_teamless_origin() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let teamless = format!("{KEY}:{CHANNEL}:{ROOT_TS}");
    let thread = import_teamless_root(&store, &connector, &teamless).await?;

    let result = execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message_changed.json"),
        "Ev-edit-teamless",
    )
    .await;

    assert!(
        matches!(&result, Err(crate::gateway_ingress::GatewayCommandError::Retry(error))
            if error.to_string() == "Slack target message has not been imported"),
        "{result:?}"
    );
    let root = store.thread_state(BOARD, &thread).await?.root().cloned().unwrap();
    assert_eq!(root.content.as_option().unwrap().markdown, "teamless root");
    Ok(())
}

#[tokio::test]
async fn executor_rejects_a_root_post_through_a_teamless_source_binding() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture_bound_to(&store, &format!("{KEY}:{CHANNEL}")).await?;

    let result = execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message.json"),
        "Ev-root-teamless",
    )
    .await;

    assert!(
        matches!(&result, Err(crate::gateway_ingress::GatewayCommandError::Retry(error))
            if error.to_string() == "Slack channel T0123/C0123 has no connector source binding"),
        "{result:?}"
    );
    let external = format!("{KEY}:{TEAM}:{CHANNEL}:{ROOT_TS}");
    assert!(
        store
            .find_connector_root(BOARD, &connector, &external, None)
            .await?
            .is_none()
    );
    let teamless = format!("{KEY}:{CHANNEL}:{ROOT_TS}");
    assert!(
        store
            .find_connector_root(BOARD, &connector, &teamless, None)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn executor_keeps_mentions_links_and_file_refs_and_replaces_links_once() -> anyhow::Result<()> {
    const RICH_TS: &str = "1730000003.000400";
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    let ingress = start_ingress(store.clone(), connector.clone()).await?;
    publish(&js, "message", "Ev-root", include_bytes!("fixtures/message.json")).await?;
    let linked_thread = wait_for_root(&store, &connector).await?;
    let linked = store
        .thread_state(BOARD, &linked_thread)
        .await?
        .root()
        .unwrap()
        .id
        .clone();
    ingress.shutdown().await?;

    execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message_rich.json"),
        "Ev-rich",
    )
    .await
    .unwrap();
    let external = format!("{KEY}:{TEAM}:{CHANNEL}:{RICH_TS}");
    let (thread, _) = store
        .find_connector_root(BOARD, &connector, &external, None)
        .await?
        .expect("rich root imported");
    let state = store.thread_state(BOARD, &thread).await?;
    let root = state.root().unwrap();
    let markdown = &root.content.as_option().unwrap().markdown;
    assert!(!markdown.contains("<@"), "{markdown}");
    let metadata = root.sync_import.as_option().unwrap();
    let handles: Vec<&str> = metadata
        .mentioned
        .as_option()
        .map(|mentioned| mentioned.entries.iter().map(|entry| entry.handle.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(handles.len(), 2, "{handles:?}");
    assert!(handles.iter().any(|handle| handle.contains("U0456")), "{handles:?}");
    assert!(handles.iter().any(|handle| handle.contains("U0789")), "{handles:?}");
    let links = root.connector_links();
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].message.as_deref(), Some(linked.as_str()));
    assert_eq!(
        links[0].snapshot.as_option().map(|snapshot| snapshot.author.as_str()),
        Some("Sam Example")
    );
    assert_eq!(links[1].message, None, "the other channel was never imported");
    let attachments = &root.content.as_option().unwrap().attachments;
    assert_eq!(attachments.len(), 1, "{attachments:?}");
    assert_eq!(slack_file(&attachments[0]).1.file_id, "F0123");
    assert_eq!(
        attachments[0].availability,
        Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into())
    );

    execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message_changed_unfurl.json"),
        "Ev-unfurl",
    )
    .await
    .unwrap();
    let state = store.thread_state(BOARD, &thread).await?;
    let links = state.root().unwrap().connector_links().to_vec();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].message.as_deref(), Some(linked.as_str()));

    let before = last_sequence(&js).await?;
    let again = execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message_changed_unfurl.json"),
        "Ev-unfurl-again",
    )
    .await;
    assert!(
        matches!(again, Err(crate::gateway_ingress::GatewayCommandError::AlreadyApplied)),
        "{again:?}"
    );
    assert_eq!(last_sequence(&js).await?, before);
    Ok(())
}

#[tokio::test]
async fn a_stale_link_change_does_not_replace_newer_links() -> anyhow::Result<()> {
    const RICH_TS: &str = "1730000003.000400";
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message_rich.json"),
        "Ev-rich",
    )
    .await
    .unwrap();
    let external = format!("{KEY}:{TEAM}:{CHANNEL}:{RICH_TS}");
    let (thread, _) = store
        .find_connector_root(BOARD, &connector, &external, None)
        .await?
        .expect("rich root imported");
    execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message_changed_unfurl.json"),
        "Ev-unfurl",
    )
    .await
    .unwrap();
    let newer = store
        .thread_state(BOARD, &thread)
        .await?
        .root()
        .unwrap()
        .connector_links()
        .to_vec();
    assert_eq!(newer.len(), 1);
    assert!(newer[0].snapshot.is_set(), "the unfurl attached a snapshot");

    let unfurl: serde_json::Value = serde_json::from_slice(include_bytes!("fixtures/message_changed_unfurl.json"))?;
    let changed_at = |event_ts: &str| {
        let mut payload = unfurl.clone();
        payload["event"]["ts"] = serde_json::Value::from(event_ts);
        payload["event"]["event_ts"] = serde_json::Value::from(event_ts);
        payload["event"]["message"]["attachments"] = serde_json::json!([]);
        serde_json::to_vec(&payload).unwrap()
    };

    let before = last_sequence(&js).await?;
    let stale = execute_once(
        &store,
        &connector,
        "message",
        &changed_at("1730000005.000000"),
        "Ev-stale",
    )
    .await;
    assert!(
        matches!(stale, Err(crate::gateway_ingress::GatewayCommandError::AlreadyApplied)),
        "{stale:?}"
    );
    assert_eq!(last_sequence(&js).await?, before);
    let kept = store
        .thread_state(BOARD, &thread)
        .await?
        .root()
        .unwrap()
        .connector_links()
        .to_vec();
    assert_eq!(kept, newer, "the older change event does not replace newer links");

    let mut late_edit = unfurl.clone();
    late_edit["event"]["ts"] = serde_json::Value::from("1730000004.500000");
    late_edit["event"]["event_ts"] = serde_json::Value::from("1730000004.500000");
    late_edit["event"]["message"]["text"] = serde_json::Value::from("edited before the unfurl");
    late_edit["event"]["message"]["edited"] = serde_json::json!({"user": "U0123", "ts": "1730000004.000000"});
    execute_once(
        &store,
        &connector,
        "message",
        &serde_json::to_vec(&late_edit)?,
        "Ev-late-edit",
    )
    .await
    .unwrap();
    let root = store.thread_state(BOARD, &thread).await?.root().unwrap().clone();
    assert_eq!(
        root.content.as_option().unwrap().markdown,
        "edited before the unfurl",
        "a newer link change does not hold back an older edit"
    );

    execute_once(
        &store,
        &connector,
        "message",
        &changed_at("1730000007.000000"),
        "Ev-newest",
    )
    .await
    .unwrap();
    let newest = store
        .thread_state(BOARD, &thread)
        .await?
        .root()
        .unwrap()
        .connector_links()
        .to_vec();
    assert_eq!(newest.len(), 1);
    assert!(!newest[0].snapshot.is_set(), "a newer change event replaces the links");
    Ok(())
}

fn changed_payload(
    base: &[u8],
    event_ts: &str,
    text: &str,
    previous_text: &str,
    attachments: serde_json::Value,
    edited_ts: Option<&str>,
) -> Vec<u8> {
    let mut payload: serde_json::Value = serde_json::from_slice(base).unwrap();
    payload["event"]["ts"] = event_ts.into();
    payload["event"]["event_ts"] = event_ts.into();
    payload["event"]["message"]["text"] = text.into();
    payload["event"]["message"]["attachments"] = attachments;
    match edited_ts {
        Some(ts) => payload["event"]["message"]["edited"] = serde_json::json!({"user": "U0123", "ts": ts}),
        None => {
            payload["event"]["message"].as_object_mut().unwrap().remove("edited");
        }
    }
    payload["event"]["previous_message"]["text"] = previous_text.into();
    payload["event"]["previous_message"]
        .as_object_mut()
        .unwrap()
        .remove("edited");
    serde_json::to_vec(&payload).unwrap()
}

fn origin_context(message: &Message) -> Option<&str> {
    message
        .sync_import
        .as_option()
        .and_then(|metadata| metadata.origin.as_option())
        .and_then(|origin| origin.context.as_deref())
}

#[tokio::test]
async fn executor_equal_links_change_records_a_newer_links_revision() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message.json"),
        "Ev-root",
    )
    .await
    .unwrap();
    let external = format!("{KEY}:{TEAM}:{CHANNEL}:{ROOT_TS}");
    let (thread, _) = store
        .find_connector_root(BOARD, &connector, &external, None)
        .await?
        .expect("root imported");

    let removal = changed_payload(
        include_bytes!("fixtures/message_changed.json"),
        "1730000005.000000",
        "hello from Slack",
        "hello from Slack",
        serde_json::json!([]),
        None,
    );
    let applied = execute_once(&store, &connector, "message", &removal, "Ev-links-remove").await;
    assert!(applied.is_ok(), "{applied:?}");
    let root = store.thread_state(BOARD, &thread).await?.root().unwrap().clone();
    assert!(root.connector_links().is_empty());
    assert_eq!(origin_context(&root), Some("1730000000.000100/1730000005.000000"));

    let addition = changed_payload(
        include_bytes!("fixtures/message_changed.json"),
        "1730000004.000000",
        "hello from Slack",
        "hello from Slack",
        serde_json::json!([{
            "is_msg_unfurl": true,
            "channel_id": "C0123",
            "ts": ROOT_TS,
            "from_url": "https://example.slack.com/archives/C0123/p1730000000000100",
            "author_id": "U0123",
            "author_name": "Sam Example",
            "text": "hello from Slack"
        }]),
        None,
    );
    let stale = execute_once(&store, &connector, "message", &addition, "Ev-links-add").await;
    assert!(matches!(stale, Err(GatewayCommandError::AlreadyApplied)), "{stale:?}");
    let root = store.thread_state(BOARD, &thread).await?.root().unwrap().clone();
    assert!(root.connector_links().is_empty(), "the stale unfurl is not applied");
    assert_eq!(origin_context(&root), Some("1730000000.000100/1730000005.000000"));
    Ok(())
}

#[tokio::test]
async fn executor_equal_edit_records_a_newer_edit_revision() -> anyhow::Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    create_stream(&js).await?;
    let store = crate::Store::open(js.clone()).await?;
    let (_manager, connector) = fixture(&store).await?;
    execute_once(
        &store,
        &connector,
        "message",
        include_bytes!("fixtures/message.json"),
        "Ev-root",
    )
    .await
    .unwrap();
    let external = format!("{KEY}:{TEAM}:{CHANNEL}:{ROOT_TS}");
    let (thread, _) = store
        .find_connector_root(BOARD, &connector, &external, None)
        .await?
        .expect("root imported");

    let equal = changed_payload(
        include_bytes!("fixtures/message_changed.json"),
        "1730000005.000000",
        "hello from Slack",
        "hello from Slack",
        serde_json::json!([]),
        Some("1730000005.000000"),
    );
    let applied = execute_once(&store, &connector, "message", &equal, "Ev-edit-equal").await;
    assert!(applied.is_ok(), "{applied:?}");
    let root = store.thread_state(BOARD, &thread).await?.root().unwrap().clone();
    assert_eq!(root.content.as_option().unwrap().markdown, "hello from Slack");
    assert_eq!(origin_context(&root), Some("1730000005.000000"));

    let stale = changed_payload(
        include_bytes!("fixtures/message_changed.json"),
        "1730000004.000000",
        "stale edit",
        "hello from Slack",
        serde_json::json!([]),
        Some("1730000004.000000"),
    );
    let stale = execute_once(&store, &connector, "message", &stale, "Ev-edit-stale").await;
    assert!(matches!(stale, Err(GatewayCommandError::AlreadyApplied)), "{stale:?}");
    let root = store.thread_state(BOARD, &thread).await?.root().unwrap().clone();
    assert_eq!(
        root.content.as_option().unwrap().markdown,
        "hello from Slack",
        "the stale edit is not applied"
    );
    assert_eq!(origin_context(&root), Some("1730000005.000000"));
    Ok(())
}
