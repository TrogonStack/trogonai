use super::*;
use clap::CommandFactory;
use trogonai_proto::peers::v1alpha1 as peer;

fn direct_send(to: impl Into<String>, key: impl Into<String>) -> Operation {
    Operation::Send {
        to: Some(to.into()),
        role: None,
        budget: None,
        require_capability: Vec::new(),
        key: key.into(),
        wait_for_worker_seconds: None,
        queue_for_seconds: None,
    }
}

fn role_send(role: impl Into<String>, budget: u64, capabilities: &[&str], key: impl Into<String>) -> Operation {
    Operation::Send {
        to: None,
        role: Some(role.into()),
        budget: NonZeroU64::new(budget),
        require_capability: capabilities.iter().map(|value| (*value).to_owned()).collect(),
        key: key.into(),
        wait_for_worker_seconds: None,
        queue_for_seconds: None,
    }
}

#[test]
fn private_input_is_bounded_and_retries_preserve_bytes() -> Result<()> {
    let command = direct_send("a".repeat(64), "checkout-1");
    for bytes in [vec![], vec![0xff], vec![b'x'; MAX_MESSAGE_BYTES + 1]] {
        assert!(read_assignment(&command, bytes.as_slice()).is_err());
    }
    let request = read_assignment(&command, "review\n".as_bytes())?.ok_or_else(|| anyhow!("assignment"))?;
    assert_eq!(request.text.as_deref(), Some("review\n"));
    assert_eq!(request.idempotency_key.as_deref(), Some("checkout-1"));
    assert_eq!(request.recipient_peer_id.as_deref(), Some("a".repeat(64).as_str()));
    assert!(!request.attachment_ref.is_set());
    assert!(!request.private_role.is_set());
    assert!(request.reply_to_message_id.is_none());
    assert!(request.queue_for_seconds.is_none());
    Ok(())
}

#[test]
fn private_role_send_omits_recipient_and_sorts_capabilities() -> Result<()> {
    let request = read_assignment(
        &role_send("reviewer", 3, &["verify", "code"], "role-1"),
        "review\n".as_bytes(),
    )?
    .ok_or_else(|| anyhow!("assignment"))?;
    assert!(request.recipient_peer_id.is_none());
    assert!(request.reply_to_message_id.is_none());
    assert_eq!(request.idempotency_key.as_deref(), Some("role-1"));
    assert_eq!(request.text.as_deref(), Some("review\n"));
    assert!(request.queue_for_seconds.is_none());
    let target = request
        .private_role
        .as_option()
        .ok_or_else(|| anyhow!("private role"))?;
    assert_eq!(target.role_id.as_deref(), Some("reviewer"));
    assert_eq!(target.budget, Some(3));
    assert_eq!(
        target.required_capabilities,
        vec!["code".to_owned(), "verify".to_owned()]
    );
    Ok(())
}

#[test]
fn private_role_send_rejects_malformed_mixes_and_reserved_keys() -> Result<()> {
    assert!(
        read_assignment(
            &Operation::Send {
                to: Some("a".repeat(64)),
                role: Some("reviewer".into()),
                budget: NonZeroU64::new(3),
                require_capability: Vec::new(),
                key: "checkout-1".into(),
                wait_for_worker_seconds: None,
                queue_for_seconds: None,
            },
            "review\n".as_bytes(),
        )
        .is_err()
    );
    assert!(
        read_assignment(
            &Operation::Send {
                to: Some("a".repeat(64)),
                role: None,
                budget: None,
                require_capability: vec!["code".into()],
                key: "checkout-1".into(),
                wait_for_worker_seconds: None,
                queue_for_seconds: None,
            },
            "review\n".as_bytes(),
        )
        .is_err()
    );
    assert!(
        read_assignment(
            &Operation::Send {
                to: None,
                role: Some("reviewer".into()),
                budget: None,
                require_capability: Vec::new(),
                key: "checkout-1".into(),
                wait_for_worker_seconds: None,
                queue_for_seconds: None,
            },
            "review\n".as_bytes(),
        )
        .is_err()
    );
    assert!(read_assignment(&direct_send("a".repeat(64), "managed-reply-1"), "review\n".as_bytes()).is_err());
    assert!(read_assignment(&role_send("reviewer", 3, &[], "managed-reply-1"), "review\n".as_bytes()).is_err());
    Ok(())
}

#[test]
fn private_role_capabilities_must_be_opaque_unique_and_bounded() -> Result<()> {
    assert!(read_assignment(&role_send("reviewer", 3, &[""], "role-1"), "review\n".as_bytes()).is_err());
    assert!(read_assignment(&role_send("reviewer", 3, &[" code"], "role-1"), "review\n".as_bytes()).is_err());
    assert!(
        read_assignment(
            &role_send("reviewer", 3, &[&"a".repeat(MAX_OPAQUE_BYTES + 1)], "role-1"),
            "review\n".as_bytes(),
        )
        .is_err()
    );
    assert!(
        read_assignment(
            &role_send("reviewer", 3, &["code", "code"], "role-1"),
            "review\n".as_bytes()
        )
        .is_err()
    );
    let too_many: Vec<String> = (0..=MAX_REQUIRED_CAPABILITIES)
        .map(|index| format!("cap-{index}"))
        .collect();
    assert!(
        read_assignment(
            &Operation::Send {
                to: None,
                role: Some("reviewer".into()),
                budget: NonZeroU64::new(3),
                require_capability: too_many,
                key: "role-1".into(),
                wait_for_worker_seconds: None,
                queue_for_seconds: None,
            },
            "review\n".as_bytes(),
        )
        .is_err()
    );
    assert!(read_assignment(&role_send("", 3, &[], "role-1"), "review\n".as_bytes()).is_err());
    assert!(read_assignment(&role_send(" review", 3, &[], "role-1"), "review\n".as_bytes()).is_err());
    Ok(())
}

#[test]
fn send_requires_exclusive_direct_or_role_address() {
    let base = [
        "team-peer",
        "--tenant",
        "tenant",
        "--caller",
        "remy",
        "--connection",
        "conn",
        "--installation",
        "install",
        "--session",
        "session",
        "--collaboration",
        "collab",
        "send",
    ];
    let parse = |rest: &[&str]| Options::command().try_get_matches_from(base.iter().chain(rest));
    assert!(parse(&["--key", "checkout-1"]).is_err());
    assert!(parse(&["--to", &"a".repeat(64), "--key", "checkout-1"]).is_ok());
    assert!(parse(&["--to", &"a".repeat(64), "--request-id", "checkout-1"]).is_ok());
    assert!(parse(&["--role", "reviewer", "--budget", "3", "--key", "role-1"]).is_ok());
    assert!(
        parse(&[
            "--role",
            "reviewer",
            "--budget",
            "3",
            "--require-capability",
            "code",
            "--require-capability",
            "verify",
            "--key",
            "role-1",
        ])
        .is_ok()
    );
    assert!(parse(&["--role", "reviewer", "--key", "role-1"]).is_err());
    assert!(parse(&["--budget", "3", "--key", "role-1"]).is_err());
    assert!(
        parse(&[
            "--to",
            &"a".repeat(64),
            "--role",
            "reviewer",
            "--budget",
            "3",
            "--key",
            "x"
        ])
        .is_err()
    );
    assert!(parse(&["--to", &"a".repeat(64), "--budget", "3", "--key", "x"]).is_err());
    assert!(parse(&["--role", "reviewer", "--budget", "0", "--key", "role-1"]).is_err());
    assert!(parse(&["--to", &"a".repeat(64), "--require-capability", "code", "--key", "x",]).is_err());
    assert!(
        parse(&[
            "--role",
            "reviewer",
            "--budget",
            "3",
            "--key",
            "role-1",
            "--wait-for-worker-seconds",
            "15",
        ])
        .is_ok()
    );
    assert!(
        parse(&[
            "--role",
            "reviewer",
            "--budget",
            "3",
            "--key",
            "role-1",
            "--wait-for-worker-seconds",
            "0",
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "--role",
            "reviewer",
            "--budget",
            "3",
            "--key",
            "role-1",
            "--wait-for-worker-seconds",
            "301",
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "--to",
            &"a".repeat(64),
            "--key",
            "checkout-1",
            "--wait-for-worker-seconds",
            "15",
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "--role",
            "reviewer",
            "--budget",
            "3",
            "--key",
            "role-1",
            "--queue-for-seconds",
            "30",
        ])
        .is_ok()
    );
    assert!(
        parse(&[
            "--role",
            "reviewer",
            "--budget",
            "3",
            "--key",
            "role-1",
            "--queue-for-seconds",
            "0",
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "--role",
            "reviewer",
            "--budget",
            "3",
            "--key",
            "role-1",
            "--queue-for-seconds",
            "301",
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "--to",
            &"a".repeat(64),
            "--key",
            "checkout-1",
            "--queue-for-seconds",
            "30",
        ])
        .is_err()
    );
    assert!(
        parse(&[
            "--role",
            "reviewer",
            "--budget",
            "3",
            "--key",
            "role-1",
            "--wait-for-worker-seconds",
            "15",
            "--queue-for-seconds",
            "30",
        ])
        .is_err()
    );
}

#[test]
fn only_explicit_no_eligible_worker_is_retryable() {
    // google.rpc.Code wire values: keep the matcher pinned to NOT_FOUND + exact text.
    assert!(is_no_eligible_worker(5, NO_ELIGIBLE_WORKER));
    assert!(!is_no_eligible_worker(5, "team not found"));
    assert!(!is_no_eligible_worker(7, NO_ELIGIBLE_WORKER));
    assert!(!is_no_eligible_worker(7, "managed peer operation denied"));
    assert!(!is_no_eligible_worker(16, "managed peer operation denied"));
    assert!(!is_no_eligible_worker(10, "assignment key conflict"));
    assert!(!is_no_eligible_worker(13, NO_ELIGIBLE_WORKER));
    assert!(!is_no_eligible_worker(4, NO_ELIGIBLE_WORKER));
}

#[test]
fn wait_for_worker_keeps_the_same_role_request_bytes() -> Result<()> {
    let waiting = Operation::Send {
        to: None,
        role: Some("reviewer".into()),
        budget: NonZeroU64::new(3),
        require_capability: vec!["verify".into()],
        key: "role-wait-1".into(),
        wait_for_worker_seconds: Some(15),
        queue_for_seconds: None,
    };
    let with_wait = read_assignment(&waiting, "review\n".as_bytes())?.ok_or_else(|| anyhow!("assignment"))?;
    let without = read_assignment(
        &role_send("reviewer", 3, &["verify"], "role-wait-1"),
        "review\n".as_bytes(),
    )?
    .ok_or_else(|| anyhow!("assignment"))?;
    assert_eq!(with_wait, without);
    assert!(with_wait.recipient_peer_id.is_none());
    assert!(with_wait.queue_for_seconds.is_none());
    assert_eq!(with_wait.idempotency_key.as_deref(), Some("role-wait-1"));
    assert_eq!(with_wait.text.as_deref(), Some("review\n"));
    Ok(())
}

#[test]
fn queue_for_seconds_sets_identical_request_terms() -> Result<()> {
    let queued = Operation::Send {
        to: None,
        role: Some("reviewer".into()),
        budget: NonZeroU64::new(3),
        require_capability: vec!["verify".into()],
        key: "role-queue-1".into(),
        wait_for_worker_seconds: None,
        queue_for_seconds: Some(30),
    };
    let with_queue = read_assignment(&queued, "review\n".as_bytes())?.ok_or_else(|| anyhow!("assignment"))?;
    let without = read_assignment(
        &role_send("reviewer", 3, &["verify"], "role-queue-1"),
        "review\n".as_bytes(),
    )?
    .ok_or_else(|| anyhow!("assignment"))?;
    assert_eq!(with_queue.queue_for_seconds, Some(30));
    assert!(without.queue_for_seconds.is_none());
    assert_eq!(with_queue.idempotency_key, without.idempotency_key);
    assert_eq!(with_queue.text, without.text);
    assert_eq!(with_queue.private_role, without.private_role);
    assert!(with_queue.recipient_peer_id.is_none());
    assert!(with_queue.reply_to_message_id.is_none());
    assert!(!with_queue.attachment_ref.is_set());
    Ok(())
}

#[test]
fn queued_receipt_requires_positive_deadline_without_message() {
    let accepted = SendResponse {
        message: peer::MessageMetadata {
            message_id: Some("m".repeat(64)),
            ..Default::default()
        }
        .into(),
        queued_until_ms: None,
    };
    assert_eq!(queued_receipt(&accepted).ok(), Some(false));

    let queued = SendResponse {
        queued_until_ms: Some(1_700_000_000_000),
        ..Default::default()
    };
    assert_eq!(queued_receipt(&queued).ok(), Some(true));

    let both = SendResponse {
        message: peer::MessageMetadata {
            message_id: Some("m".repeat(64)),
            ..Default::default()
        }
        .into(),
        queued_until_ms: Some(1_700_000_000_000),
    };
    assert!(queued_receipt(&both).is_err());

    let neither = SendResponse::default();
    assert!(queued_receipt(&neither).is_err());

    let zero = SendResponse {
        queued_until_ms: Some(0),
        ..Default::default()
    };
    assert!(queued_receipt(&zero).is_err());
}

#[test]
fn discovery_preserves_the_cursor_without_exposing_attachment_details() -> Result<()> {
    let id = "a".repeat(64);
    let page = discover::project(peer::RosterResponse {
        peers: vec![peer::PeerPresence {
            peer_id: Some(id.clone()),
            display_name: Some("remy".into()),
            availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
            ..Default::default()
        }],
        next_page_token: Some(id.clone()),
    })?;
    assert_eq!(page["next_page_token"], id);
    assert_eq!(page["peers"][0]["peer_id"], id);
    assert_eq!(page["peers"][0]["display_name"], "remy");
    assert_eq!(page["peers"][0]["availability"], "busy");
    assert_eq!(page["peers"][0]["delivery_capability"], "on_user_prompt");
    assert_eq!(page["peers"][0].as_object().map(|row| row.len()), Some(4));
    assert!(discover::project(peer::RosterResponse::default())?["next_page_token"].is_null());
    Ok(())
}

#[test]
fn run_review_flags_are_optional_and_paired() {
    let base = [
        "team-peer",
        "--tenant",
        "tenant",
        "--caller",
        "remy",
        "--connection",
        "conn",
        "--installation",
        "install",
        "--session",
        "session",
        "--collaboration",
        "collab",
        "run",
        "--acp-prefix",
        "checkout_reviewer",
    ];
    let parse = |rest: &[&str]| Options::command().try_get_matches_from(base.iter().chain(rest));
    assert!(parse(&[]).is_ok());
    assert!(parse(&["--max-turns", "8"]).is_ok());
    assert!(parse(&["--review-project", "shop"]).is_err());
    assert!(parse(&["--review-team", "checkout"]).is_err());
    assert!(parse(&["--review-on-demand"]).is_err());
    assert!(
        parse(&[
            "--review-project",
            "shop",
            "--review-team",
            "checkout",
            "--review-on-demand"
        ])
        .is_ok()
    );
    assert!(parse(&["--review-project", "shop", "--review-team", "checkout"]).is_ok());
}

#[test]
fn run_role_requires_scope_budget_and_acp_prefix() {
    let args = [
        "team-peer",
        "--tenant",
        "tenant",
        "--caller",
        "remy",
        "--connection",
        "conn",
        "--installation",
        "install",
        "--session",
        "session",
        "--collaboration",
        "collab",
        "run-role",
        "--acp-prefix",
        "checkout_reviewer",
        "--project",
        "proj",
        "--team",
        "checkout",
        "--role",
        "reviewer",
    ];
    let parse = |rest: &[&str]| Options::command().try_get_matches_from(args.iter().chain(rest));
    assert!(parse(&[]).is_err());
    assert!(parse(&["--max-budget", "0"]).is_err());
    assert!(parse(&["--max-budget", "3", "--wait-seconds", "301"]).is_err());
    assert!(parse(&["--max-budget", "3", "--wait-seconds", "30"]).is_ok());
}

#[test]
fn opaque_inputs_reject_control_or_oversized_values() -> Result<()> {
    assert_eq!(opaque("role", "reviewer")?, "reviewer");
    assert!(opaque("role", "").is_err());
    assert!(opaque("role", " review").is_err());
    assert!(opaque("role", "a".repeat(MAX_OPAQUE_BYTES + 1)).is_err());
    assert!(opaque("role", "bad\n").is_err());
    Ok(())
}

#[test]
fn status_requires_a_request_id() {
    let base = [
        "team-peer",
        "--tenant",
        "tenant",
        "--caller",
        "remy",
        "--connection",
        "conn",
        "--installation",
        "install",
        "--session",
        "session",
        "--collaboration",
        "collab",
        "status",
    ];
    let parse = |rest: &[&str]| Options::command().try_get_matches_from(base.iter().chain(rest));
    assert!(parse(&[]).is_err());
    assert!(parse(&["--request-id", "checkout-1"]).is_ok());
    assert!(parse(&["--key", "checkout-1"]).is_ok());
    assert!(parse(&["--request-id", "managed-reply-parent"]).is_err());
}

#[test]
fn await_reply_requires_from_reply_to_and_acp_prefix() -> Result<()> {
    let from = "a".repeat(64);
    let base = [
        "team-peer",
        "--tenant",
        "tenant",
        "--caller",
        "remy",
        "--connection",
        "conn",
        "--installation",
        "install",
        "--session",
        "session",
        "--collaboration",
        "collab",
        "await-reply",
    ];
    let parse = |rest: &[&str]| Options::try_parse_from(base.iter().chain(rest));
    let args = ["--from", &from, "--reply-to", "checkout-1", "--acp-prefix", "checkout"];
    let parsed = parse(&args)?;
    assert!(matches!(parsed.operation,
        Operation::AwaitReply { from: reviewer, reply_to, acp_prefix }
            if reviewer.as_str() == from && reply_to.as_str() == "checkout-1" && acp_prefix == "checkout"));
    for start in [0, 2, 4] {
        let mut incomplete = args.to_vec();
        incomplete.drain(start..start + 2);
        assert!(parse(&incomplete).is_err());
    }
    for (index, invalid) in [(1, "not-a-peer"), (3, "bad id"), (3, "")] {
        let mut invalid_args = args;
        invalid_args[index] = invalid;
        assert!(parse(&invalid_args).is_err());
    }
    for flag in ["--max-turns", "--review-project", "--role", "--budget"] {
        let mut extra = args.to_vec();
        extra.extend([flag, "1"]);
        assert!(parse(&extra).is_err());
    }
    Ok(())
}

#[test]
fn run_post_requires_exact_handoff_scope_and_broker_account() -> Result<()> {
    let from = "a".repeat(64);
    let base = [
        "team-peer",
        "--tenant",
        "tenant",
        "--caller",
        "remy",
        "--connection",
        "conn",
        "--installation",
        "install",
        "--session",
        "session",
        "--collaboration",
        "collab",
        "run-post",
    ];
    let parse = |rest: &[&str]| Options::try_parse_from(base.iter().chain(rest));
    let args = [
        "--acp-prefix",
        "checkout",
        "--from",
        &from,
        "--handoff",
        "handoff-1",
        "--broker-account",
        "demo-broker",
        "--project",
        "shop",
        "--team",
        "checkout",
        "--channel",
        "reviews",
    ];
    let parsed = parse(&args)?;
    let Operation::RunPost {
        acp_prefix,
        from: reviewer,
        handoff,
        broker_account,
        project,
        team,
        channel,
    } = parsed.operation
    else {
        panic!("expected run-post");
    };
    assert_eq!(acp_prefix, "checkout");
    assert_eq!(reviewer.as_str(), from);
    assert_eq!(handoff.as_str(), "handoff-1");
    assert_eq!(broker_account, "demo-broker");
    assert_eq!(project, "shop");
    assert_eq!(team, "checkout");
    assert_eq!(channel, "reviews");
    for start in [0, 2, 4, 6, 8, 10, 12] {
        let mut incomplete = args.to_vec();
        incomplete.drain(start..start + 2);
        assert!(parse(&incomplete).is_err());
    }
    for (index, invalid) in [(3, "not-a-peer"), (5, "bad id"), (5, "")] {
        let mut invalid_args = args;
        invalid_args[index] = invalid;
        assert!(parse(&invalid_args).is_err());
    }
    for flag in ["--max-turns", "--reply-to", "--role", "--budget"] {
        let mut extra = args.to_vec();
        extra.extend([flag, "1"]);
        assert!(parse(&extra).is_err());
    }
    assert!(
        read_assignment(
            &Operation::RunPost {
                acp_prefix,
                from: reviewer,
                handoff,
                broker_account,
                project,
                team,
                channel,
            },
            br#"{"text":"no"}"#.as_slice()
        )?
        .is_none()
    );
    Ok(())
}

#[test]
fn review_cycle_requires_disclosure_and_pins_the_terms_in_the_first_request() -> Result<()> {
    let worker = "b".repeat(64);
    let args = [
        "team-peer",
        "--tenant",
        "tenant",
        "--caller",
        "lead",
        "--connection",
        "conn",
        "--installation",
        "install",
        "--session",
        "session",
        "--collaboration",
        "collab",
        "review-cycle",
        "--implementer",
        &worker,
        "--role",
        "reviewer",
        "--budget",
        "3",
        "--request-id",
        "feature-1",
        "--acp-prefix",
        "checkout",
    ];
    assert!(Options::try_parse_from(args).is_err());
    let parse = |caps: [&str; 2]| -> Result<SendRequest> {
        let options = Options::try_parse_from(args.into_iter().chain([
            "--share-for-review",
            "--require-capability",
            caps[0],
            "--require-capability",
            caps[1],
        ]))?;
        read_assignment(&options.operation, "Guard payment retries".as_bytes())?.ok_or_else(unconfirmed)
    };
    let original = parse(["test", "verify"])?;
    assert_eq!(original, parse(["verify", "test"])?);
    assert_eq!(original.recipient_peer_id, Some(worker.clone()));
    assert_ne!(original.text, parse(["test", "lint"])?.text);
    assert!(parse(["test", "test"]).is_err());
    Ok(())
}
