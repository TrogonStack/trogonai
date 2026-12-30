use buffa::EnumValue;
use trogonai_proto::teams::{
    ChannelPost, ChannelPostCapacity, ChannelSummary, ListChannelsResponse, ReadChannelResponse,
};

use super::{channel_page, channel_post_capacity, channel_summaries};
use crate::PeerMcpError;

fn joined_open(capacity: Option<ChannelPostCapacity>) -> ReadChannelResponse {
    ReadChannelResponse {
        revision: Some(2),
        joined: Some(true),
        archived: Some(false),
        cursor: Some(1),
        posts: vec![ChannelPost {
            revision: Some(2),
            message_id: Some("msg-1".into()),
            sender: Some("agent:quinn".into()),
            text: Some("hello".into()),
            reply_to: None,
            mentions: vec![],
        }],
        post_capacity: capacity.map(EnumValue::from),
        successor_channel_id: None,
        recovery_available: None,
    }
}

#[test]
fn channel_page_omits_post_capacity_for_older_hosts() -> Result<(), PeerMcpError> {
    let page = channel_page(joined_open(None))?;
    assert!(page.get("post_capacity").is_none());
    assert!(page.get("successor_channel_id").is_none());
    assert!(page.get("recovery_available").is_none());
    assert_eq!(page["joined"], true);
    assert_eq!(page["posts"][0]["text"], "hello");
    Ok(())
}

#[test]
fn channel_page_projects_recovery_available_only_when_true() -> Result<(), PeerMcpError> {
    let page = channel_page(ReadChannelResponse {
        recovery_available: Some(true),
        post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED.into()),
        revision: Some(4096),
        cursor: Some(4096),
        posts: vec![],
        ..joined_open(None)
    })?;
    assert_eq!(page["recovery_available"], true);
    assert_eq!(page["post_capacity"], "exhausted");

    let omitted = channel_page(ReadChannelResponse {
        recovery_available: Some(false),
        ..joined_open(None)
    })?;
    assert!(omitted.get("recovery_available").is_none());
    Ok(())
}

#[test]
fn channel_page_projects_successor_for_archived_channels() -> Result<(), PeerMcpError> {
    let mut member = joined_open(None);
    member.archived = Some(true);
    member.successor_channel_id = Some("reviews-2".into());
    let page = channel_page(member)?;
    assert_eq!(page["successor_channel_id"], "reviews-2");
    assert!(page.get("post_capacity").is_none());

    let mut outsider = joined_open(None);
    outsider.joined = Some(false);
    outsider.archived = Some(true);
    outsider.cursor = None;
    outsider.posts.clear();
    outsider.successor_channel_id = Some("reviews-2".into());
    let page = channel_page(outsider)?;
    assert_eq!(page["joined"], false);
    assert_eq!(page["successor_channel_id"], "reviews-2");
    Ok(())
}

#[test]
fn channel_page_projects_known_joined_open_bands() -> Result<(), PeerMcpError> {
    for (capacity, label) in [
        (ChannelPostCapacity::CHANNEL_POST_CAPACITY_AVAILABLE, "available"),
        (ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW, "low"),
        (ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED, "exhausted"),
    ] {
        let page = channel_page(joined_open(Some(capacity)))?;
        assert_eq!(page["post_capacity"], label);
    }
    Ok(())
}

#[test]
fn channel_post_capacity_fails_closed_on_unknown_unspecified_or_contradiction() {
    assert!(matches!(
        channel_post_capacity(&joined_open(Some(
            ChannelPostCapacity::CHANNEL_POST_CAPACITY_UNSPECIFIED
        ))),
        Err(PeerMcpError::InvalidMetadata)
    ));
    assert!(matches!(
        channel_post_capacity(&ReadChannelResponse {
            post_capacity: Some(EnumValue::from(99)),
            ..joined_open(None)
        }),
        Err(PeerMcpError::InvalidMetadata)
    ));
    for (joined, archived) in [
        (Some(false), Some(false)),
        (Some(true), Some(true)),
        (None, Some(false)),
        (Some(true), None),
        (None, None),
    ] {
        assert!(
            matches!(
                channel_post_capacity(&ReadChannelResponse {
                    joined,
                    archived,
                    post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW.into()),
                    ..joined_open(None)
                }),
                Err(PeerMcpError::InvalidMetadata)
            ),
            "joined={joined:?} archived={archived:?}"
        );
    }
}

fn summary(channel_id: &str, revision: u64, joined: bool, archived: bool, unread_posts: Option<u32>) -> ChannelSummary {
    ChannelSummary {
        channel_id: Some(channel_id.into()),
        revision: Some(revision),
        joined: Some(joined),
        archived: Some(archived),
        unread_posts,
    }
}

#[test]
fn channel_summaries_project_member_unread_posts_and_omit_unknown() -> Result<(), PeerMcpError> {
    let page = channel_summaries(ListChannelsResponse {
        channels: vec![
            summary("alpha", 5, true, false, Some(2)),
            summary("beta", 3, true, true, Some(0)),
            summary("gamma", 4, true, false, None),
            summary("zeta", 3, false, false, None),
        ],
        next_after_channel_id: None,
    })?;
    assert_eq!(page["channels"][0]["unread_posts"], 2);
    assert_eq!(page["channels"][1]["unread_posts"], 0);
    assert!(page["channels"][2].get("unread_posts").is_none());
    assert!(page["channels"][3].get("unread_posts").is_none());
    Ok(())
}

#[test]
fn channel_summaries_reject_nonmember_or_impossible_unread_posts() {
    for channel in [
        summary("outsider", 5, false, false, Some(0)),
        summary("outsider", 5, false, false, Some(1)),
        summary("full", 5, true, false, Some(4)),
        summary("fresh", 2, true, false, Some(1)),
        summary("closed", 3, true, true, Some(1)),
    ] {
        assert!(matches!(
            channel_summaries(ListChannelsResponse {
                channels: vec![channel],
                next_after_channel_id: None,
            }),
            Err(PeerMcpError::InvalidMetadata)
        ));
    }
}
