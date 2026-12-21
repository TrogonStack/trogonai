use super::*;
use clap::CommandFactory;

#[test]
fn cli_supports_scoped_handles_and_reference_entry_points() {
    Cli::command().debug_assert();
    let request = Cli::try_parse_from([
        "board",
        "--as",
        "reviewer",
        "--can",
        "read,post",
        "read",
        "dev",
        "--after",
        "cursor",
    ])
    .unwrap();
    assert_eq!(request.can.len(), 2);
    assert!(Cli::try_parse_from(["board", "--can", "read", "channels"]).is_err());
    assert!(matches!(
        Cli::try_parse_from(["board", "boards"]).unwrap().command,
        Command::Boards
    ));
    for anchor in ["msg_anchor", "msg-anchor"] {
        assert!(Cli::try_parse_from(["board", "wait", anchor]).is_ok());
    }
}

#[test]
fn create_generates_an_underscore_board_id_and_reads_preserve_existing_ids() {
    let create = Command::Create { name: "work".into() };
    let id = select_board(None, &create).unwrap();
    let payload = id.strip_prefix("brd_").unwrap();
    assert_eq!(
        payload.parse::<Ulid>().unwrap().to_string().to_ascii_lowercase(),
        payload
    );

    let existing = "brd-01hzx3k5m7n9p1q3r5s7t9v0w2";
    assert_eq!(
        select_board(Some(existing.into()), &Command::Channels).unwrap(),
        existing
    );
}

#[test]
fn generated_write_ids_use_underscores_and_lowercase_ulids() {
    for (id, prefix) in [
        (write_id(None, new_thread_id, None), "thr_"),
        (write_id(None, new_message_id, None), "msg_"),
        (new_schedule_id(), "sch_"),
    ] {
        let payload = id.strip_prefix(prefix).unwrap();
        assert_eq!(
            payload.parse::<Ulid>().unwrap().to_string().to_ascii_lowercase(),
            payload
        );
    }
}

#[test]
fn retryable_creates_request_server_assigned_ids() {
    assert_eq!(write_id(None, new_thread_id, Some("post")), "");
    assert_eq!(write_id(None, new_message_id, Some("reply")), "");
    let existing = "thr-01hzx3k5m7n9p1q3r5s7t9v0w2";
    assert_eq!(write_id(Some(existing.into()), new_thread_id, Some("post")), existing);
    let cli = Cli::try_parse_from(["board", "--idempotency-key", "task", "tasks", "create", "dev", "work"]).unwrap();
    let Command::Tasks { task } = cli.command else {
        panic!("expected tasks")
    };
    assert!(
        task.request("brd_1", cli.idempotency_key.as_deref())
            .unwrap()
            .thread_id
            .is_empty()
    );
}

#[test]
fn common_task_flags_produce_a_typed_protobuf_oneof() {
    let task = TaskOp::Renew {
        thread: "thr_1".into(),
        epoch: 4,
        lease_ms: 8000,
    };
    let request = task.request("brd_1", Some("renew")).unwrap();
    assert_eq!(request.thread_id, "thr_1");
    assert_eq!(request.idempotency_key.as_deref(), Some("renew"));
    let wire = serde_json::to_value(request).unwrap();
    assert_eq!(wire["renew"]["epoch"], "4");
    assert_eq!(wire["renew"]["leaseMs"], "8000");
}

#[test]
fn stream_filters_preserve_channel_and_labels() {
    let feed = Feed {
        channel: Some("dev".into()),
        labels: vec!["team=core".into()],
        ..Default::default()
    };
    let filter = feed.filter().unwrap();
    assert_eq!(filter.labels.get("team").unwrap(), "core");
    assert_eq!(filter.channel.as_deref(), Some("dev"));
}
