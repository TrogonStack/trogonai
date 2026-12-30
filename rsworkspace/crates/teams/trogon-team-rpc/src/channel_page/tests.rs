use super::*;
use buffa::EnumValue;
use trogon_team::CHANNEL_HISTORY_LIMIT;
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
        recovery_available: None,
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
        recovery_available: None,
        ..joined_open()
    }
}

fn recovery_page(revision: u64, capacity: Option<ChannelPostCapacity>) -> ReadChannelResponse {
    ReadChannelResponse {
        revision: Some(revision),
        cursor: Some(revision.min(CHANNEL_HISTORY_LIMIT.get())),
        posts: vec![],
        post_capacity: capacity.map(EnumValue::from),
        recovery_available: Some(true),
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

#[test]
fn recovery_available_accepts_window_and_exhausted_or_omitted_capacity() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    assert!(valid_channel_page(
        &recovery_page(limit, Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED)),
        32,
        None,
        "reviews"
    ));
    assert!(valid_channel_page(
        &recovery_page(
            RECOVERY_REVISION_MAX,
            Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED)
        ),
        32,
        None,
        "reviews"
    ));
    assert!(valid_channel_page(&recovery_page(limit, None), 32, None, "reviews"));
    let mut mid = recovery_page(limit + 1, Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED));
    mid.cursor = Some(limit);
    assert!(valid_channel_page(&mid, 32, Some(limit), "reviews"));
}

#[test]
fn recovery_reads_archived_pages_but_rejects_posts_and_cursors_past_the_base() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let mut page = archived_page(true);
    page.revision = Some(limit + 1);
    page.recovery_available = Some(true);
    page.successor_channel_id = Some("reviews-2".into());
    assert!(valid_channel_page(&page, 32, None, "reviews"));
    page.posts[0].revision = Some(limit + 1);
    assert!(!valid_channel_page(&page, 32, None, "reviews"));
    page.posts.clear();
    page.cursor = Some(limit + 1);
    assert!(!valid_channel_page(&page, 32, None, "reviews"));
}

#[test]
fn recovery_available_fails_closed_outside_window_or_with_headroom() {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    assert!(!valid_channel_page(
        &recovery_page(limit - 1, Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED)),
        32,
        None,
        "reviews"
    ));
    assert!(!valid_channel_page(
        &recovery_page(
            RECOVERY_REVISION_MAX + 1,
            Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED)
        ),
        32,
        None,
        "reviews"
    ));
    for capacity in [
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_AVAILABLE,
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW,
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_UNSPECIFIED,
    ] {
        assert!(!valid_channel_page(
            &recovery_page(limit, Some(capacity)),
            32,
            None,
            "reviews"
        ));
    }
    let mut archived = recovery_page(limit, Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED));
    archived.archived = Some(true);
    assert!(!valid_channel_page(&archived, 32, None, "reviews"));
}
