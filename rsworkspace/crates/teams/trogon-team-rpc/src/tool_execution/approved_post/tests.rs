use super::*;
use sha2::{Digest as _, Sha256};
use trogonai_proto::teams::{ProjectId, TeamId};

fn operation() -> ProvisionedToolOperation {
    ProvisionedToolOperation {
        broker_account: "demo-broker".into(),
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: "remy".into(),
        agent_revision: 1,
        managed_session_id: "managed-remy".into(),
        native_session_id: "session-remy".into(),
        installation_id: "installation-remy".into(),
        caller_id: "remy".into(),
        peer_id: "peer-remy".into(),
        connector_id: "connector-1".into(),
        generation: 1,
        handoff_id: "handoff-1".into(),
        attachment_id: "attachment-1".into(),
        reserved_turn: 1,
        tool_call_id: "tool-call-1".into(),
        operation_name: OPERATION.into(),
        operation_digest: hex::encode(Sha256::digest(OPERATION.as_bytes())),
        arguments_digest: hex::encode(Sha256::digest(request().encode_to_vec())),
        expires_at_ms: 1_000,
    }
}

fn request() -> PostToChannelRequest {
    PostToChannelRequest {
        project_id: ProjectId { value: "shop".into() }.into(),
        team_id: TeamId {
            value: Some("checkout".into()),
        }
        .into(),
        channel_id: Some("tool-post".into()),
        expected_revision: Some(3),
        request_id: Some("tool-post-1".into()),
        text: Some("fixture channel note after signed approval".into()),
        mentions: vec![],
        reply_to: None,
    }
}

#[test]
fn post_binds_both_authorities_and_the_rpc_caller() -> Result<()> {
    let mut op = operation();
    let post = request();
    check_post(&op, "demo-broker", "demo", "remy", &post)?;
    for (broker, tenant, caller) in [
        ("other", "demo", "remy"),
        ("demo-broker", "other", "remy"),
        ("demo-broker", "demo", "quinn"),
    ] {
        assert!(check_post(&op, broker, tenant, caller, &post).is_err());
    }
    op.operation_name = "other".into();
    assert!(check_post(&op, "demo-broker", "demo", "remy", &post).is_err());
    Ok(())
}

#[test]
fn post_requires_the_exact_channel_scope_and_complete_request() {
    let op = operation();
    let rejected = |r| assert!(check_post(&op, "demo-broker", "demo", "remy", &r).is_err());
    rejected(PostToChannelRequest {
        project_id: ProjectId { value: "other".into() }.into(),
        ..request()
    });
    rejected(PostToChannelRequest {
        team_id: TeamId {
            value: Some("other".into()),
        }
        .into(),
        ..request()
    });
    rejected(PostToChannelRequest {
        channel_id: None,
        ..request()
    });
    rejected(PostToChannelRequest {
        request_id: None,
        ..request()
    });
    rejected(PostToChannelRequest {
        expected_revision: Some(0),
        ..request()
    });
    rejected(PostToChannelRequest {
        text: Some("   ".into()),
        ..request()
    });
}

#[test]
fn turn_requires_the_exact_native_session_and_handoff() -> Result<()> {
    let op = operation();
    check_turn(&op, "session-remy", "handoff-1")?;
    assert!(check_turn(&op, "other-session", "handoff-1").is_err());
    assert!(check_turn(&op, "session-remy", "other-handoff").is_err());
    assert!(check_turn(&op, "other-session", "other-handoff").is_err());
    assert!(check_turn(&op, "", "handoff-1").is_err());
    assert!(check_turn(&op, "session-remy", "").is_err());
    Ok(())
}

fn attachment() -> peer::AttachmentRef {
    peer::AttachmentRef {
        peer_id: Some("peer-remy".into()),
        connector_id: Some("connector-1".into()),
        generation: Some(1),
        ..Default::default()
    }
}

#[test]
fn reservation_requires_the_exact_attachment_and_attempt() -> Result<()> {
    let op = operation();
    check_reservation(&op, &attachment(), 1)?;
    assert!(check_reservation(&op, &attachment(), 2).is_err());
    assert!(check_reservation(&op, &attachment(), 0).is_err());
    for mismatch in [
        peer::AttachmentRef {
            peer_id: Some("other".into()),
            ..attachment()
        },
        peer::AttachmentRef {
            connector_id: Some("other".into()),
            ..attachment()
        },
        peer::AttachmentRef {
            generation: Some(2),
            ..attachment()
        },
        peer::AttachmentRef {
            peer_id: None,
            ..attachment()
        },
        peer::AttachmentRef {
            connector_id: None,
            ..attachment()
        },
        peer::AttachmentRef {
            generation: None,
            ..attachment()
        },
    ] {
        assert!(check_reservation(&op, &mismatch, 1).is_err());
    }
    Ok(())
}

#[test]
fn session_reports_posted_only_for_the_committed_revision_and_message() -> Result<()> {
    let receipt = |revision, id: Option<&str>| PostToChannelResponse {
        revision,
        message_id: id.map(str::to_owned),
    };
    check_receipt(4, receipt(Some(4), Some("message")))?;
    assert!(check_receipt(4, receipt(Some(3), Some("message"))).is_err());
    assert!(check_receipt(4, receipt(None, Some("message"))).is_err());
    assert!(check_receipt(4, receipt(Some(4), None)).is_err());
    assert!(check_receipt(4, receipt(Some(4), Some("  "))).is_err());
    Ok(())
}
