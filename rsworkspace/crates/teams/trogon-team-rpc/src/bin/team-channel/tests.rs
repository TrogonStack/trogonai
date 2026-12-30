use buffa::EnumValue;
use trogonai_proto::teams::{ChannelPost, ChannelPostCapacity, ChannelSummary};

use super::*;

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

fn summary(id: &str, revision: u64, archived: bool) -> ChannelSummary {
    ChannelSummary {
        channel_id: Some(id.into()),
        revision: Some(revision),
        joined: Some(false),
        archived: Some(archived),
        unread_posts: None,
    }
}

#[test]
fn channel_posts_preserve_bytes_and_reject_unbounded_input() -> Result<()> {
    assert_eq!(read_text("é\n".as_bytes())?, "é\n");
    assert_eq!(read_text("é".repeat(1024).as_bytes())?.len(), 2048);
    for bytes in [b" \n".to_vec(), vec![0xff], vec![b'x'; 2049]] {
        assert!(read_text(bytes.as_slice()).is_err());
    }
    Ok(())
}

#[test]
fn agent_channel_access_requires_scope_and_never_accepts_administration_or_sender_flags() -> Result<()> {
    let base = [
        "team-channel",
        "--tenant",
        "demo",
        "--caller",
        "remy",
        "--connection",
        "conn",
        "--project",
        "shop",
        "--team",
        "checkout",
        "--channel",
        "reviews",
    ];
    let parse = |args: &[&str]| Options::try_parse_from(base.iter().chain(args));
    assert!(parse(&["read"]).is_ok());
    assert!(parse(&["read", "--after-revision", "0"]).is_err());
    assert!(parse(&["read", "--limit", "129"]).is_err());
    assert!(parse(&["archive"]).is_err());
    assert!(parse(&["create"]).is_err());
    assert!(parse(&["join", "--revision", "0"]).is_err());
    assert!(parse(&["post", "--request-id", "r", "--revision", "2", "--sender", "quinn"]).is_err());
    assert!(
        parse(&[
            "post",
            "--request-id",
            "r",
            "--revision",
            "2",
            "--mention",
            "agent:quinn"
        ])
        .is_ok()
    );
    assert!(parse(&["rotate-preflight"]).is_err());
    assert!(parse(&["rotate-preflight", "--successor", "reviews-2"]).is_err());
    assert!(parse(&["rotate-preflight", "--revision", "2"]).is_err());
    let same_name = parse(&["rotate-preflight", "--successor", "reviews", "--revision", "2"])?;
    assert!(require_channel_unless_list(&same_name).is_err());
    let preflight = parse(&["rotate-preflight", "--successor", "reviews-2", "--revision", "2"])?;
    require_channel_unless_list(&preflight)?;
    assert!(matches!(preflight.operation, Operation::RotatePreflight { .. }));
    Ok(())
}

#[test]
fn list_discovers_channels_without_requiring_a_channel_id() -> anyhow::Result<()> {
    let shared = [
        "team-channel",
        "--tenant",
        "demo",
        "--caller",
        "remy",
        "--connection",
        "conn",
        "--project",
        "shop",
        "--team",
        "checkout",
    ];
    let parse = |args: &[&str]| Options::try_parse_from(shared.iter().chain(args));
    let list = parse(&["list"])?;
    assert!(require_channel_unless_list(&list).is_ok());
    let resumed = parse(&["list", "--page-size", "1", "--after-channel-id", "release"])?;
    require_channel_unless_list(&resumed)?;
    assert!(parse(&["list", "--page-size", "0"]).is_err());
    assert!(parse(&["list", "--page-size", "129"]).is_err());
    assert!(require_channel_unless_list(&parse(&["list", "--after-channel-id", " "])?).is_err());
    let read = parse(&["read"])?;
    assert!(require_channel_unless_list(&read).is_err());
    let scoped_list = parse(&["--channel", "reviews", "list"])?;
    assert!(require_channel_unless_list(&scoped_list).is_err());
    Ok(())
}

#[test]
fn list_rejects_ignored_or_mismatched_continuations() -> Result<()> {
    let mut response = ListChannelsResponse {
        channels: vec![trogonai_proto::teams::ChannelSummary {
            channel_id: Some("release".into()),
            revision: Some(1),
            joined: Some(false),
            archived: Some(false),
            unread_posts: None,
        }],
        next_after_channel_id: None,
    };
    assert!(
        summaries(response.clone(), 1, None)?
            .get("next_after_channel_id")
            .is_none()
    );
    assert!(summaries(response.clone(), 1, Some("release")).is_err());
    response.next_after_channel_id = Some("other".into());
    assert!(summaries(response.clone(), 1, None).is_err());
    response.next_after_channel_id = Some("release".into());
    assert!(summaries(response.clone(), 2, None).is_err());
    assert_eq!(
        summaries(response, 1, Some("alpha"))?["next_after_channel_id"],
        "release"
    );
    Ok(())
}

#[test]
fn list_projects_member_unread_posts_and_rejects_impossible_counts() -> Result<()> {
    let joined = |revision, archived, unread_posts| ChannelSummary {
        channel_id: Some("reviews".into()),
        revision: Some(revision),
        joined: Some(true),
        archived: Some(archived),
        unread_posts,
    };
    let page = summaries(
        ListChannelsResponse {
            channels: vec![
                joined(5, false, Some(2)),
                ChannelSummary {
                    channel_id: Some("stale".into()),
                    revision: Some(3),
                    joined: Some(true),
                    archived: Some(true),
                    unread_posts: Some(0),
                },
                ChannelSummary {
                    channel_id: Some("unknown".into()),
                    revision: Some(4),
                    joined: Some(true),
                    archived: Some(false),
                    unread_posts: None,
                },
            ],
            next_after_channel_id: None,
        },
        3,
        None,
    )?;
    assert_eq!(page["channels"][0]["unread_posts"], 2);
    assert_eq!(page["channels"][1]["unread_posts"], 0);
    assert!(page["channels"][2].get("unread_posts").is_none());

    for invalid in [
        ChannelSummary {
            channel_id: Some("outsider".into()),
            revision: Some(5),
            joined: Some(false),
            archived: Some(false),
            unread_posts: Some(0),
        },
        joined(5, false, Some(4)),
        joined(2, false, Some(1)),
        joined(3, true, Some(1)),
    ] {
        assert!(
            summaries(
                ListChannelsResponse {
                    channels: vec![invalid],
                    next_after_channel_id: None,
                },
                1,
                None,
            )
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn read_page_projects_post_capacity_for_joined_open_channels_only() -> Result<()> {
    let older = render_read(joined_open(None), 32, None, "reviews")?;
    assert!(older.get("post_capacity").is_none());
    assert!(older.get("successor_channel_id").is_none());
    assert!(older.get("recovery_available").is_none());
    assert_eq!(older["posts"][0]["text"], "hello");

    for (capacity, label) in [
        (ChannelPostCapacity::CHANNEL_POST_CAPACITY_AVAILABLE, "available"),
        (ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW, "low"),
        (ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED, "exhausted"),
    ] {
        assert_eq!(
            render_read(joined_open(Some(capacity)), 32, None, "reviews")?["post_capacity"],
            label
        );
    }

    assert!(
        render_read(
            joined_open(Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_UNSPECIFIED)),
            32,
            None,
            "reviews"
        )
        .is_err()
    );
    assert!(
        render_read(
            ReadChannelResponse {
                post_capacity: Some(EnumValue::from(99)),
                ..joined_open(None)
            },
            32,
            None,
            "reviews"
        )
        .is_err()
    );
    assert!(
        render_read(
            ReadChannelResponse {
                joined: Some(false),
                posts: vec![],
                cursor: None,
                post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_AVAILABLE.into()),
                ..joined_open(None)
            },
            32,
            None,
            "reviews"
        )
        .is_err()
    );
    assert!(
        render_read(
            ReadChannelResponse {
                archived: Some(true),
                post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW.into()),
                ..joined_open(None)
            },
            32,
            None,
            "reviews"
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn read_page_projects_successor_for_archived_channels_including_nonmembers() -> Result<()> {
    let mut member = joined_open(None);
    member.archived = Some(true);
    member.successor_channel_id = Some("reviews-2".into());
    let page = render_read(member, 32, None, "reviews")?;
    assert_eq!(page["successor_channel_id"], "reviews-2");
    assert!(page.get("post_capacity").is_none());

    let mut outsider = joined_open(None);
    outsider.joined = Some(false);
    outsider.archived = Some(true);
    outsider.cursor = None;
    outsider.posts.clear();
    outsider.successor_channel_id = Some("reviews-2".into());
    let clean = render_read(outsider, 32, None, "reviews")?;
    assert_eq!(clean["joined"], false);
    assert_eq!(clean["archived"], true);
    assert_eq!(clean["successor_channel_id"], "reviews-2");
    assert_eq!(clean["posts"], Value::Array(vec![]));

    let mut open = joined_open(None);
    open.successor_channel_id = Some("reviews-2".into());
    assert!(render_read(open, 32, None, "reviews").is_err());

    let mut self_link = joined_open(None);
    self_link.archived = Some(true);
    self_link.successor_channel_id = Some("reviews".into());
    assert!(render_read(self_link, 32, None, "reviews").is_err());
    Ok(())
}

#[test]
fn read_rejects_invalid_pages_before_projecting_posts() {
    let mut missing_sender = joined_open(None);
    missing_sender.posts[0].sender = None;
    assert!(render_read(missing_sender, 32, None, "reviews").is_err_and(|error| !error.to_string().contains("hello")));

    let mut invalid = joined_open(None);
    for text in [" \n".to_owned(), "é".repeat(1025)] {
        invalid.posts[0].text = Some(text);
        assert!(render_read(invalid.clone(), 1, None, "reviews").is_err());
    }
    invalid.posts[0].text = Some("é".repeat(1024));
    assert!(render_read(invalid.clone(), 1, None, "reviews").is_ok());
    invalid.posts[0].mentions = vec!["agent:remy".into(), "agent:remy".into()];
    assert!(render_read(invalid, 1, None, "reviews").is_err());

    let mut page = joined_open(None);
    page.revision = Some(3);
    page.posts.push(ChannelPost {
        revision: Some(3),
        message_id: Some("msg-2".into()),
        ..page.posts[0].clone()
    });
    assert!(render_read(page.clone(), 1, None, "reviews").is_err());
    assert!(render_read(page.clone(), 2, None, "reviews").is_ok());
    assert!(render_read(page.clone(), 2, Some(2), "reviews").is_err());
    page.posts.reverse();
    assert!(render_read(page, 2, None, "reviews").is_err());
}

#[test]
fn read_preserves_durable_cursor_ahead_of_after_and_clean_nonmember() -> Result<()> {
    let mut continued = joined_open(None);
    continued.revision = Some(6);
    continued.cursor = Some(5);
    continued.posts[0].revision = Some(6);
    let page = render_read(continued, 32, Some(2), "reviews")?;
    assert_eq!(page["cursor"], 5);
    assert_eq!(page["posts"][0]["revision"], 6);

    let mut outsider = joined_open(None);
    outsider.joined = Some(false);
    outsider.cursor = None;
    assert!(render_read(outsider.clone(), 32, None, "reviews").is_err());
    outsider.posts.clear();
    let clean = render_read(outsider, 32, None, "reviews")?;
    assert_eq!(clean["joined"], false);
    assert!(clean["cursor"].is_null());
    assert_eq!(clean["posts"], Value::Array(vec![]));
    assert!(clean.get("successor_channel_id").is_none());
    Ok(())
}

#[test]
fn read_page_projects_recovery_available_only_when_true() -> Result<()> {
    let omitted = render_read(joined_open(None), 32, None, "reviews")?;
    assert!(omitted.get("recovery_available").is_none());

    let limit = CHANNEL_HISTORY_LIMIT.get();
    let page = render_read(
        ReadChannelResponse {
            revision: Some(limit),
            cursor: Some(limit),
            posts: vec![],
            post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED.into()),
            recovery_available: Some(true),
            ..joined_open(None)
        },
        32,
        None,
        "reviews",
    )?;
    assert_eq!(page["recovery_available"], true);
    assert_eq!(page["post_capacity"], "exhausted");

    let false_flag = render_read(
        ReadChannelResponse {
            recovery_available: Some(false),
            ..joined_open(None)
        },
        32,
        None,
        "reviews",
    )?;
    assert!(false_flag.get("recovery_available").is_none());

    assert!(
        render_read(
            ReadChannelResponse {
                revision: Some(limit),
                cursor: Some(limit),
                posts: vec![],
                post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW.into()),
                recovery_available: Some(true),
                ..joined_open(None)
            },
            32,
            None,
            "reviews"
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn rotation_reports_headroom_without_treating_an_existing_name_as_a_receipt() -> Result<()> {
    let revision = NonZeroU64::MIN;
    let source = summary("reviews", 1, false);
    let ready = rotate_preflight_report(&source, "reviews-2", revision, false, 1)?;
    assert_eq!(ready["ready"], true);
    assert_eq!(ready["history_slots_remaining"], CHANNEL_HISTORY_LIMIT.get() - 1);
    assert_eq!(ready["blockers"], Value::Array(vec![]));
    let existing = rotate_preflight_report(&source, "reviews-2", revision, true, 2)?;
    assert_eq!(existing["ready"], false);
    assert_eq!(existing["blockers"], Value::from(vec!["successor_exists"]));
    assert!(rotate_preflight_report(&source, "reviews", revision, false, 1).is_err());
    Ok(())
}

#[test]
fn rotation_blocks_stale_closed_or_exhausted_directories() -> Result<()> {
    let full = summary("reviews", CHANNEL_HISTORY_LIMIT.get(), true);
    let report = rotate_preflight_report(&full, "next", NonZeroU64::MIN, false, DIRECTORY_LIMIT)?;
    assert_eq!(report["ready"], false);
    assert_eq!(report["history_slots_remaining"], 0);
    assert_eq!(
        report["blockers"],
        Value::from(vec![
            "stale_revision",
            "source_archived",
            "history_exhausted",
            "directory_full"
        ])
    );
    let invalid = summary("reviews", 0, false);
    assert!(rotate_preflight_report(&invalid, "next", NonZeroU64::MIN, false, 1).is_err());
    Ok(())
}

#[test]
fn rotation_tolerates_recovery_revisions_without_authorizing_them() -> Result<()> {
    let limit = CHANNEL_HISTORY_LIMIT.get();
    let expected = NonZeroU64::try_from(limit + 10)?;
    let recovered = summary("reviews", expected.get(), false);
    let report = rotate_preflight_report(&recovered, "next", expected, false, 1)?;
    assert_eq!(report["ready"], false);
    assert_eq!(report["history_slots_remaining"], 0);
    assert_eq!(report["blockers"], Value::from(vec!["history_exhausted"]));

    let ceiling = summary("reviews", RECOVERY_REVISION_MAX, false);
    let at_ceiling = rotate_preflight_report(&ceiling, "next", NonZeroU64::try_from(RECOVERY_REVISION_MAX)?, false, 1)?;
    assert_eq!(at_ceiling["ready"], false);
    assert_eq!(at_ceiling["history_slots_remaining"], 0);
    assert_eq!(at_ceiling["blockers"], Value::from(vec!["history_exhausted"]));

    let beyond = summary("reviews", RECOVERY_REVISION_MAX + 1, false);
    assert!(rotate_preflight_report(&beyond, "next", NonZeroU64::MIN, false, 1).is_err());
    Ok(())
}
