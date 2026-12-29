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
    }
}

fn summary(id: &str, revision: u64, archived: bool) -> ChannelSummary {
    ChannelSummary {
        channel_id: Some(id.into()),
        revision: Some(revision),
        joined: Some(false),
        archived: Some(archived),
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
fn approved_post_requires_operation_pins_and_rejects_ordinary_post_flags() -> Result<()> {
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
    let operation_id = "a".repeat(64);
    let pins = [
        "approved-post",
        "--request-id",
        "r",
        "--revision",
        "2",
        "--operation-id",
        operation_id.as_str(),
        "--operation-revision",
        "3",
        "--broker-account",
        "demo-broker",
    ];
    let approved = parse(&pins)?;
    require_channel_unless_list(&approved)?;
    assert!(matches!(
        approved.operation,
        Operation::ApprovedPost {
            operation_revision,
            broker_account,
            ..
        } if operation_revision.get() == 3 && broker_account == "demo-broker"
    ));
    for index in [5, 7, 9] {
        let mut missing = pins.to_vec();
        missing.drain(index..index + 2);
        assert!(parse(&missing).is_err());
    }
    for (index, bad) in [
        (6, "A".repeat(64)),
        (6, "a".repeat(63)),
        (8, "0".into()),
        (10, " ".into()),
        (0, "post".into()),
    ] {
        let mut invalid = pins;
        invalid[index] = &bad;
        assert!(parse(&invalid).is_err());
    }
    Ok(())
}

#[test]
fn post_digests_reuse_post_flags_without_broker_identity() -> Result<()> {
    let base = [
        "team-channel",
        "--tenant",
        "demo",
        "--project",
        "shop",
        "--team",
        "checkout",
        "--channel",
        "reviews",
    ];
    let parse = |args: &[&str]| Options::try_parse_from(base.iter().chain(args));
    let digests = parse(&[
        "post-digests",
        "--request-id",
        "r",
        "--revision",
        "2",
        "--mention",
        "agent:quinn",
    ])?;
    require_channel_unless_list(&digests)?;
    assert!(matches!(digests.operation, Operation::PostDigests(_)));
    assert!(require_broker(&digests).is_err());
    assert!(parse(&["post-digests", "--request-id", "r"]).is_err());
    assert!(parse(&["post-digests", "--revision", "2"]).is_err());
    assert!(parse(&["post-digests", "--request-id", "r", "--revision", "0"]).is_err());
    let with_caller = Options::try_parse_from(
        base.iter().chain(
            [
                "--caller",
                "remy",
                "post-digests",
                "--request-id",
                "r",
                "--revision",
                "2",
            ]
            .iter(),
        ),
    )?;
    assert!(require_channel_unless_list(&with_caller).is_err());
    let networked = Options::try_parse_from(base.iter().chain(["read"].iter()))?;
    assert!(require_broker(&networked).is_err());
    Ok(())
}

#[test]
fn approved_post_refuses_a_missing_receipt() {
    assert!(
        post_receipt(PostToChannelResponse {
            revision: None,
            message_id: Some("msg-1".into()),
        })
        .is_err()
    );
    assert!(
        post_receipt(PostToChannelResponse {
            revision: Some(4),
            message_id: None,
        })
        .is_err()
    );
    assert!(
        post_receipt(PostToChannelResponse {
            revision: Some(4),
            message_id: Some(String::new()),
        })
        .is_err()
    );
    let receipt = post_receipt(PostToChannelResponse {
        revision: Some(4),
        message_id: Some("msg-1".into()),
    })
    .expect("complete receipt");
    assert_eq!(receipt["revision"], 4);
    assert_eq!(receipt["message_id"], "msg-1");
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
fn read_page_projects_post_capacity_for_joined_open_channels_only() -> Result<()> {
    let older = page(joined_open(None))?;
    assert!(older.get("post_capacity").is_none());
    assert_eq!(older["posts"][0]["text"], "hello");

    for (capacity, label) in [
        (ChannelPostCapacity::CHANNEL_POST_CAPACITY_AVAILABLE, "available"),
        (ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW, "low"),
        (ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED, "exhausted"),
    ] {
        assert_eq!(page(joined_open(Some(capacity)))?["post_capacity"], label);
    }

    assert!(
        page(joined_open(Some(
            ChannelPostCapacity::CHANNEL_POST_CAPACITY_UNSPECIFIED
        )))
        .is_err()
    );
    assert!(
        page(ReadChannelResponse {
            post_capacity: Some(EnumValue::from(99)),
            ..joined_open(None)
        })
        .is_err()
    );
    assert!(
        page(ReadChannelResponse {
            joined: Some(false),
            posts: vec![],
            cursor: None,
            post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_AVAILABLE.into()),
            ..joined_open(None)
        })
        .is_err()
    );
    assert!(
        page(ReadChannelResponse {
            archived: Some(true),
            post_capacity: Some(ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW.into()),
            ..joined_open(None)
        })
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
