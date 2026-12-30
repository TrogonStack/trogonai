use super::*;

fn options(grants: &[&str]) -> Result<Options> {
    let base = [
        "team-grants",
        "--tenant",
        "demo",
        "--caller",
        "sol",
        "--connection",
        "c1",
    ];
    Ok(Options::try_parse_from(
        base.into_iter()
            .chain(grants.iter().flat_map(|grant| ["--grant", *grant])),
    )?)
}

#[test]
fn explicit_services_are_independent_and_caller_scoped() -> Result<()> {
    for (name, service, methods) in [
        (
            "peer",
            "PeerService",
            &[
                "Enroll",
                "Heartbeat",
                "Detach",
                "Roster",
                "Send",
                "Status",
                "PrepareBatch",
                "AcknowledgeBatch",
            ][..],
        ),
        (
            "channel",
            "TeamChannelService",
            &[
                "ListChannels",
                "JoinChannel",
                "LeaveChannel",
                "ReadChannel",
                "PostToChannel",
                "AdvanceReaderCursor",
            ][..],
        ),
        ("channel-post", "TeamChannelService", &["PostToChannel"][..]),
        (
            "job",
            "TeamJobService",
            &["GetJob", "SubmitReview", "SubmitStepResult"][..],
        ),
        (
            "input",
            "TeamInputService",
            &["RequestSessionInput", "GetSessionInput"][..],
        ),
        (
            "tool-permission",
            "TeamToolPermissionService",
            &[
                "RequestSessionToolPermission",
                "GetSessionToolPermission",
                "ConsumeSessionToolPermission",
                "WithdrawSessionToolPermission",
            ][..],
        ),
        (
            "private-role",
            "TeamWorkService",
            &["ListEligibleWork", "GetWork", "ClaimPrivateWork", "CompleteWork"][..],
        ),
        (
            "work",
            "TeamWorkService",
            &["ListEligibleWork", "GetWork", "ClaimWork", "RenewWork", "CompleteWork"][..],
        ),
    ] {
        let block = render(options(&[name])?)?;
        assert_eq!(block.subscribe.allow, ["_INBOX.demo.sol.c1.>"]);
        let expected: BTreeSet<_> = methods.iter().map(|m| format!("peer.v1.sol.{service}.{m}")).collect();
        assert_eq!(block.publish.allow.len(), methods.len());
        assert_eq!(block.publish.allow.into_iter().collect::<BTreeSet<_>>(), expected);
    }
    Ok(())
}

#[test]
fn grant_order_does_not_change_the_permission_block() -> Result<()> {
    let block = render(options(&["peer", "private-role", "input"])?)?;
    assert_eq!(block, render(options(&["input", "peer", "private-role"])?)?);
    assert_eq!(block.publish.allow.len(), 14);
    assert_eq!(block.subscribe.allow.len(), 1);
    Ok(())
}

#[test]
fn tool_permission_grants_never_issue_decide_authorization() -> Result<()> {
    let block = render(options(&["tool-permission"])?)?;
    assert_eq!(block.publish.allow.len(), 4);
    assert!(
        block
            .publish
            .allow
            .iter()
            .all(|subject| subject.contains("TeamToolPermissionService"))
    );
    assert!(
        !block
            .publish
            .allow
            .iter()
            .any(|subject| subject.ends_with(".DecideSessionToolPermission")),
        "team-grants must never mint DecideSessionToolPermission"
    );
    Ok(())
}

#[test]
fn missing_repeated_conflicting_and_unknown_grants_fail() -> Result<()> {
    assert!(options(&[]).is_err());
    assert!(options(&["admin"]).is_err());
    assert!(render(options(&["peer", "peer"])?).is_err());
    assert!(render(options(&["channel", "channel-post"])?).is_err());
    assert!(render(options(&["channel-post", "channel"])?).is_err());
    assert!(render(options(&["private-role", "work"])?).is_err());
    Ok(())
}

#[test]
fn refuses_wildcards_extra_tokens_and_overlong_reply_subjects() -> Result<()> {
    for value in ["", "a.b", ">", "*", "a b"] {
        for field in 0..3 {
            let mut opts = options(&["channel"])?;
            match field {
                0 => opts.caller = Some(value.into()),
                1 => opts.tenant = value.into(),
                _ => opts.connection = Some(value.into()),
            }
            assert!(render(opts).is_err());
        }
    }
    let mut opts = options(&["peer"])?;
    opts.tenant = "t".repeat(128);
    opts.connection = Some("c".repeat(128));
    assert!(render(opts).is_err());
    Ok(())
}

fn acp_options(grant: &str, extra: &[&str]) -> Result<Options> {
    Ok(Options::try_parse_from(
        [
            "team-grants",
            "--tenant",
            "demo",
            "--grant",
            grant,
            "--acp-prefix",
            "checkout_reviewer",
            "--acp-session",
            "session-remy",
        ]
        .into_iter()
        .chain(extra.iter().copied()),
    )?)
}

#[test]
fn registered_post_worker_cannot_read_channels_or_approve_its_own_request() -> Result<()> {
    let block = render(acp_options(
        "acp-client",
        &[
            "--caller",
            "remy",
            "--connection",
            "worker",
            "--grant",
            "peer",
            "--grant",
            "tool-permission",
            "--grant",
            "channel-post",
            "--acp-replies",
        ],
    )?)?;
    let team = block
        .publish
        .allow
        .iter()
        .filter(|s| s.contains("TeamChannelService") || s.contains("TeamToolPermissionService"))
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        team,
        BTreeSet::from([
            "peer.v1.remy.TeamChannelService.PostToChannel",
            "peer.v1.remy.TeamToolPermissionService.RequestSessionToolPermission",
            "peer.v1.remy.TeamToolPermissionService.GetSessionToolPermission",
            "peer.v1.remy.TeamToolPermissionService.WithdrawSessionToolPermission",
            "peer.v1.remy.TeamToolPermissionService.ConsumeSessionToolPermission",
        ])
    );
    assert!(block.subscribe.allow.iter().any(|s| s == "_INBOX.demo.remy.worker.>"));
    Ok(())
}

#[test]
fn responder_has_a_separate_inbox_and_client_replies_are_opt_in() -> Result<()> {
    let responder = render(acp_options("acp-responder", &[])?)?;
    let reply = "_INBOX.demo.acp:responder.checkout_reviewer.>";
    assert!(responder.subscribe.allow.iter().any(|s| s == reply));
    assert!(responder.publish.allow.iter().all(|s| !s.starts_with("peer.")));
    let args = [
        "--caller",
        "acp",
        "--connection",
        "checkout_reviewer",
        "--grant",
        "peer",
    ];
    let plain = render(acp_options("acp-client", &args)?)?;
    assert!(plain.publish.allow.iter().all(|s| !s.starts_with("_INBOX.")));
    assert_eq!(
        plain.subscribe.allow,
        [
            "_INBOX.demo.acp.checkout_reviewer.>",
            "checkout_reviewer.v1.session.*.client.>"
        ]
    );
    let mut replies = args.to_vec();
    replies.push("--acp-replies");
    let with_replies = render(acp_options("acp-client", &replies)?)?;
    assert_eq!(with_replies.subscribe, plain.subscribe);
    assert!(with_replies.publish.allow.contains(&reply.to_owned()));
    assert_eq!(with_replies.publish.allow.len(), plain.publish.allow.len() + 1);
    Ok(())
}

#[test]
fn acp_grants_require_complete_unambiguous_assignments() -> Result<()> {
    for flags in [
        &["--caller", "sol"][..],
        &["--connection", "c1"],
        &["--grant", "peer"],
        &["--grant", "acp-client"],
        &["--acp-replies"],
    ] {
        assert!(render(acp_options("acp-responder", flags)?).is_err());
    }
    for grant in ["acp-client", "acp-responder"] {
        assert!(render(options(&[grant])?).is_err());
        for (prefix, session) in [("A", "s"), ("a.b", "s"), ("a", "*"), ("a", "a.b"), (">", "s")] {
            let mut opts = acp_options(grant, &[])?;
            if grant == "acp-client" {
                opts.caller = Some("sol".into());
                opts.connection = Some("c1".into());
            }
            opts.acp_prefix = Some(prefix.into());
            opts.acp_session = Some(session.into());
            assert!(render(opts).is_err());
        }
    }
    assert!(render(acp_options("peer", &["--caller", "sol", "--connection", "c1"])?).is_err());
    assert!(render(acp_options("acp-client", &[])?).is_err());
    let mut opts = options(&["input"])?;
    opts.acp_replies = true;
    assert!(render(opts).is_err());
    Ok(())
}

#[test]
fn only_the_assigned_responder_can_opt_into_elicitation() -> Result<()> {
    let plain = render(acp_options("acp-responder", &[])?)?;
    let enabled = render(acp_options("acp-responder", &["--acp-elicitation"])?)?;
    assert_eq!(enabled.subscribe, plain.subscribe);
    let mut expected = plain.publish.allow;
    expected.push("checkout_reviewer.v1.session.session-remy.client.elicitation.create".to_owned());
    assert_eq!(enabled.publish.allow, expected);
    assert!(
        render(acp_options(
            "acp-client",
            &["--caller", "sol", "--connection", "c1", "--acp-elicitation"]
        )?)
        .is_err()
    );
    Ok(())
}
