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
fn list_discovers_channels_without_requiring_a_channel_id() {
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
    let list = parse(&["list"]).expect("list does not need --channel");
    assert!(require_channel_unless_list(&list).is_ok());
    let read = parse(&["read"]).expect("clap accepts optional --channel");
    assert!(require_channel_unless_list(&read).is_err());
    let scoped_list = parse(&["--channel", "reviews", "list"]).expect("clap accepts --channel");
    assert!(require_channel_unless_list(&scoped_list).is_err());
}
