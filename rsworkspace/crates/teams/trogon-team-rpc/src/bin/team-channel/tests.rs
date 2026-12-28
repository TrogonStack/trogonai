use super::*;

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
fn agent_channel_access_requires_scope_and_never_accepts_administration_or_sender_flags() {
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
