use super::*;

fn digest(marker: u8) -> [u8; 32] {
    [marker; 32]
}

fn trusted() -> ExecutionIdentity {
    ExecutionIdentity {
        operation_id: "operation-1".into(),
        handoff_id: "handoff-1".into(),
        operation_name: "shell".into(),
        operation_sha256: digest(1),
        arguments_sha256: digest(2),
    }
}

fn view<'a>(
    trusted: &'a ExecutionIdentity,
    request_id: &'a str,
    state: &'a str,
    decision: Option<&'a str>,
    revision: u64,
) -> PermissionView<'a> {
    PermissionView {
        request_id,
        handoff_id: trusted.handoff_id.as_str(),
        operation_id: trusted.operation_id.as_str(),
        revision,
        expires_at_ms: 100,
        state,
        decision,
        operation_name: trusted.operation_name.as_str(),
        operation_sha256: &trusted.operation_sha256,
        arguments_sha256: &trusted.arguments_sha256,
    }
}

#[test]
fn bind_for_consume_requires_approve_once_before_exclusive_deadline() -> Result<()> {
    let trusted = trusted();
    let approved = view(&trusted, "req-1", "approved", Some("approve_once"), 2);
    let bound = bind_for_consume(approved, &trusted, "req-1", 50)?;
    assert_eq!(
        bound,
        BoundApproval {
            request_id: "req-1".into(),
            revision: 2,
            expires_at_ms: 100,
        }
    );
    assert!(bind_for_consume(approved, &trusted, "req-1", 100).is_err());
    Ok(())
}

#[test]
fn match_consumed_accepts_unambiguous_successor_revision() -> Result<()> {
    let trusted = trusted();
    let bound = BoundApproval {
        request_id: "req-1".into(),
        revision: 2,
        expires_at_ms: 100,
    };
    let consumed = view(&trusted, "req-1", "consumed", None, 3);
    match_consumed(consumed, &trusted, &bound)?;
    assert!(
        match_consumed(
            PermissionView {
                decision: Some("approve_once"),
                ..consumed
            },
            &trusted,
            &bound
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn mismatched_consumed_response_fails_closed() {
    let trusted = trusted();
    let bound = BoundApproval {
        request_id: "req-1".into(),
        revision: 2,
        expires_at_ms: 100,
    };
    let wrong_request = view(&trusted, "other", "consumed", None, 3);
    assert!(match_consumed(wrong_request, &trusted, &bound).is_err());

    let still_approved = view(&trusted, "req-1", "approved", Some("approve_once"), 2);
    assert!(match_consumed(still_approved, &trusted, &bound).is_err());

    let wrong_revision = view(&trusted, "req-1", "consumed", None, 4);
    assert!(match_consumed(wrong_revision, &trusted, &bound).is_err());
}

#[test]
fn changed_argument_digest_fails_closed() {
    let trusted = trusted();
    let changed_args = digest(9);
    let approved = PermissionView {
        arguments_sha256: &changed_args,
        ..view(&trusted, "req-1", "approved", Some("approve_once"), 2)
    };
    assert!(bind_for_consume(approved, &trusted, "req-1", 50).is_err());

    let bound = BoundApproval {
        request_id: "req-1".into(),
        revision: 2,
        expires_at_ms: 100,
    };
    let consumed = PermissionView {
        arguments_sha256: &changed_args,
        ..view(&trusted, "req-1", "consumed", None, 3)
    };
    assert!(match_consumed(consumed, &trusted, &bound).is_err());
}

#[test]
fn changed_operation_digest_or_name_fails_closed() {
    let trusted = trusted();
    let changed_op = digest(8);
    let approved = PermissionView {
        operation_sha256: &changed_op,
        ..view(&trusted, "req-1", "approved", Some("approve_once"), 2)
    };
    assert!(bind_trusted_identity(approved, &trusted).is_err());

    let mut renamed = trusted.clone();
    renamed.operation_name = "other".into();
    let approved = view(&trusted, "req-1", "approved", Some("approve_once"), 2);
    assert!(bind_trusted_identity(approved, &renamed).is_err());
}

#[test]
fn classify_approval_keeps_pending_and_never_authorizes_from_get() -> Result<()> {
    let trusted = trusted();
    let pending = view(&trusted, "req-1", "pending", None, 1);
    assert!(matches!(classify_approval(pending, 50)?, ApprovalProgress::Pending));

    let approved = view(&trusted, "req-1", "approved", Some("approve_once"), 2);
    assert!(matches!(classify_approval(approved, 50)?, ApprovalProgress::Approved));

    for (state, decision, revision) in [
        ("denied", Some("deny"), 2u64),
        ("expired", None, 1),
        ("withdrawn", None, 2),
        ("consumed", None, 3),
    ] {
        let terminal = view(&trusted, "req-1", state, decision, revision);
        assert!(classify_approval(terminal, 50).is_err(), "{state}");
    }
    Ok(())
}

#[test]
fn stale_handoff_or_operation_fails_closed() {
    let trusted = trusted();
    let mut foreign = trusted.clone();
    foreign.handoff_id = "other".into();
    let approved = view(&trusted, "req-1", "approved", Some("approve_once"), 2);
    assert!(bind_trusted_identity(approved, &foreign).is_err());

    foreign = trusted.clone();
    foreign.operation_id = "other".into();
    assert!(bind_trusted_identity(approved, &foreign).is_err());
}
