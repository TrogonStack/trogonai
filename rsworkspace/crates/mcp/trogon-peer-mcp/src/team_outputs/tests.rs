use buffa::EnumValue;
use trogonai_proto::teams::{ChannelPost, ChannelPostCapacity, ReadChannelResponse};

use super::{channel_page, channel_post_capacity};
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
    }
}

#[test]
fn channel_page_omits_post_capacity_for_older_hosts() -> Result<(), PeerMcpError> {
    let page = channel_page(joined_open(None))?;
    assert!(page.get("post_capacity").is_none());
    assert_eq!(page["joined"], true);
    assert_eq!(page["posts"][0]["text"], "hello");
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
