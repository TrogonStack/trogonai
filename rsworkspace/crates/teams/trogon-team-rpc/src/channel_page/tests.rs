use super::*;
use buffa::EnumValue;
use trogonai_proto::teams::ChannelPostCapacity;

fn joined_open() -> ReadChannelResponse {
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
        post_capacity: None,
        successor_channel_id: None,
    }
}

fn archived_page(joined: bool) -> ReadChannelResponse {
    ReadChannelResponse {
        joined: Some(joined),
        archived: Some(true),
        cursor: if joined { Some(1) } else { None },
        posts: if joined { joined_open().posts } else { vec![] },
        post_capacity: None,
        successor_channel_id: None,
        ..joined_open()
    }
}

#[test]
fn older_hosts_and_open_channels_omit_successor() {
    assert!(valid_channel_page(&joined_open(), 32, None, "reviews"));
    let mut open = joined_open();
    open.successor_channel_id = Some("reviews-2".into());
    assert!(!valid_channel_page(&open, 32, None, "reviews"));
}

#[test]
fn archived_pages_accept_distinct_successor_for_members_and_nonmembers() {
    for joined in [true, false] {
        let mut page = archived_page(joined);
        page.successor_channel_id = Some("reviews-2".into());
        assert!(valid_channel_page(&page, 32, None, "reviews"));
    }
}

#[test]
fn successor_fails_closed_on_invalid_ids_or_self_link() {
    let mut page = archived_page(false);
    for invalid in ["", " ", " reviews", "reviews\n", &"x".repeat(129)] {
        page.successor_channel_id = Some(invalid.into());
        assert!(!valid_channel_page(&page, 32, None, "reviews"));
    }
    page.successor_channel_id = Some("reviews".into());
    assert!(!valid_channel_page(&page, 32, None, "reviews"));
    page.successor_channel_id = Some("reviews-2".into());
    page.post_capacity = Some(EnumValue::from(ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW));
    assert!(!valid_channel_page(&page, 32, None, "reviews"));
}
