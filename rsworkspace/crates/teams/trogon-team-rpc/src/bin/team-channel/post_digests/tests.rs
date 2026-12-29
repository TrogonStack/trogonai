use super::super::constants::POST_TO_CHANNEL;
use super::{digest_hex, report};
use buffa::Message as _;
use trogonai_proto::teams::{PostToChannelRequest, ProjectId, TeamId};

fn request(text: &str) -> PostToChannelRequest {
    PostToChannelRequest {
        project_id: ProjectId {
            value: "shop".into(),
        }
        .into(),
        team_id: TeamId {
            value: Some("checkout".into()),
        }
        .into(),
        channel_id: Some("reviews".into()),
        expected_revision: Some(2),
        request_id: Some("r".into()),
        text: Some(text.into()),
        reply_to: None,
        mentions: vec![],
    }
}

#[test]
fn digests_name_only_the_operation_and_argument_hashes() {
    let digests = report(&request("hello"));
    assert_eq!(digests["operation_name"], POST_TO_CHANNEL);
    assert_eq!(
        digests["operation_digest"],
        digest_hex(POST_TO_CHANNEL.as_bytes())
    );
    assert_eq!(
        digests["arguments_digest"],
        digest_hex(&request("hello").encode_to_vec())
    );
    assert_eq!(digests.as_object().map(|object| object.len()), Some(3));
    assert!(digests.get("text").is_none());
    assert!(digests.get("request_id").is_none());
    assert!(digests.get("channel_id").is_none());
}

#[test]
fn argument_digest_tracks_stdin_byte_variations() {
    let base = report(&request("é\n"));
    let same = report(&request("é\n"));
    let changed = report(&request("é"));
    let padded = report(&request("é "));
    assert_eq!(base["operation_digest"], same["operation_digest"]);
    assert_eq!(base["arguments_digest"], same["arguments_digest"]);
    assert_ne!(base["arguments_digest"], changed["arguments_digest"]);
    assert_ne!(base["arguments_digest"], padded["arguments_digest"]);
    assert_eq!(
        base["operation_digest"],
        "cb668d05a9eefe682480d6ae0ac75ae8e86b1cb9b6d48cfc3da99508eb8c40d6"
    );
}

#[test]
fn argument_digest_tracks_mentions_reply_and_revision() {
    let mut with_mention = request("hello");
    with_mention.mentions = vec!["agent:quinn".into()];
    let mut with_reply = request("hello");
    with_reply.reply_to = Some("msg-1".into());
    let mut with_revision = request("hello");
    with_revision.expected_revision = Some(3);
    let base = report(&request("hello"));
    assert_ne!(base["arguments_digest"], report(&with_mention)["arguments_digest"]);
    assert_ne!(base["arguments_digest"], report(&with_reply)["arguments_digest"]);
    assert_ne!(base["arguments_digest"], report(&with_revision)["arguments_digest"]);
}
