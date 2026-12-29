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
fn missing_repeated_conflicting_and_unknown_grants_fail() -> Result<()> {
    assert!(options(&[]).is_err());
    assert!(options(&["admin"]).is_err());
    assert!(render(options(&["peer", "peer"])?).is_err());
    assert!(render(options(&["private-role", "work"])?).is_err());
    Ok(())
}

#[test]
fn refuses_wildcards_extra_tokens_and_overlong_reply_subjects() -> Result<()> {
    for value in ["", "a.b", ">", "*", "a b"] {
        for field in 0..3 {
            let mut opts = options(&["channel"])?;
            match field {
                0 => opts.caller = value.into(),
                1 => opts.tenant = value.into(),
                _ => opts.connection = value.into(),
            }
            assert!(render(opts).is_err());
        }
    }
    let mut opts = options(&["peer"])?;
    opts.tenant = "t".repeat(128);
    opts.connection = "c".repeat(128);
    assert!(render(opts).is_err());
    Ok(())
}
