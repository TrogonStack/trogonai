use std::num::NonZeroU32;

use trogon_peer::{IdempotencyKey, MessageId, PeerId, PeerValueError};
use trogon_peer_context::MAX_MESSAGE_BYTES;
use trogon_team_nats::TrustedTeamSessionRuntime;
use trogonai_proto::peers::v1alpha1::{
    AttachmentRef, MessageMetadata, MessageStatus, PeerBatch, PrivateWorkStatus, SendResponse, StatusResponse,
};

use super::{
    DirectAssignment, DirectRecovery, TrustedPeerRun, TrustedPeerRunError, accept_direct_receipt,
    accept_recovery_receipt, require_assignment_text, require_direct_key, require_pending,
};
use crate::connector::ExpectedAssignment;

const SENDER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REVIEWER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MESSAGE: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const REPLY: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

fn reviewer() -> Result<PeerId, PeerValueError> {
    PeerId::parse(REVIEWER)
}

fn key(value: &str) -> Result<IdempotencyKey, PeerValueError> {
    IdempotencyKey::new(value)
}

fn mapping() -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: "installation-quinn".into(),
        native_session_id: "session-quinn".into(),
        caller_id: "quinn".into(),
        collaboration_ref: "checkout".into(),
    }
}

fn run() -> Result<TrustedPeerRun, TrustedPeerRunError> {
    TrustedPeerRun::new(mapping(), "checkout_lead", NonZeroU32::MIN)
}

fn attachment() -> AttachmentRef {
    AttachmentRef {
        peer_id: Some(SENDER.into()),
        connector_id: Some("connector".into()),
        generation: Some(1),
    }
}

fn accepted(recipient: &str, sender: &str, reply_to: Option<&str>) -> SendResponse {
    SendResponse {
        message: MessageMetadata {
            message_id: Some(MESSAGE.into()),
            collaboration_ref: Some("checkout".into()),
            content_size_bytes: Some(4),
            recipient_peer_id: Some(recipient.into()),
            sender_peer_id: Some(sender.into()),
            reply_to_message_id: reply_to.map(str::to_owned),
            ..Default::default()
        }
        .into(),
        queued_until_ms: None,
    }
}

fn pending_status() -> StatusResponse {
    StatusResponse {
        message: accepted(REVIEWER, SENDER, None).message,
        status: Some(MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED.into()),
        managed_reply_id: Some(REPLY.into()),
        managed_reply_acknowledged: Some(false),
        ..Default::default()
    }
}

#[test]
fn refuses_blank_oversized_text_and_managed_reply_keys() -> Result<(), PeerValueError> {
    assert_eq!(
        require_assignment_text(String::new()),
        Err(TrustedPeerRunError::Assignment)
    );
    assert_eq!(
        require_assignment_text(" \n\t".into()),
        Err(TrustedPeerRunError::Assignment)
    );
    assert_eq!(
        require_assignment_text("x".repeat(MAX_MESSAGE_BYTES + 1)),
        Err(TrustedPeerRunError::Assignment)
    );
    assert!(require_assignment_text("review the payment retry".into()).is_ok());
    assert_eq!(
        require_direct_key(&key("managed-reply-parent")?),
        Err(TrustedPeerRunError::Assignment)
    );
    assert_eq!(
        require_direct_key(&key("managed-reply-")?),
        Err(TrustedPeerRunError::Assignment)
    );
    assert!(require_direct_key(&key("review-installed")?).is_ok());
    Ok(())
}

#[test]
fn refuses_self_reviewer_and_conflicting_run_modes() -> Result<(), TrustedPeerRunError> {
    let assignment =
        |target: &TrustedTeamSessionRuntime| DirectAssignment::for_session(target, "review-installed", "task".into());
    assert_eq!(
        run()?.with_direct_assignment(assignment(&mapping())?).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    let mut target = mapping();
    target.caller_id = "remy".into();
    target.native_session_id = "session-remy".into();
    let request = assignment(&target)?;
    assert!(!format!("{request:?}").contains("task"));
    let pinned = run()?.with_direct_assignment(request.clone())?;
    assert_eq!(
        pinned.with_direct_assignment(request.clone()).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    let original = MessageId::new(MESSAGE).map_err(|_| TrustedPeerRunError::Assignment)?;
    let pinned = run()?.with_expected_reply(original, request.recovery().reviewer().clone())?;
    assert_eq!(
        pinned.with_direct_assignment(request).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    for field in ["team", "collaboration", "tenant"] {
        let mut other = target.clone();
        match field {
            "team" => other.team_id = "other".into(),
            "collaboration" => other.collaboration_ref = "other".into(),
            _ => other.tenant_id = "other".into(),
        }
        assert_eq!(
            run()?.with_direct_assignment(assignment(&other)?).err(),
            Some(TrustedPeerRunError::Assignment)
        );
    }
    Ok(())
}

#[test]
fn accepts_exact_direct_receipt_correlation() -> Result<(), TrustedPeerRunError> {
    let reviewer = reviewer().map_err(|_| TrustedPeerRunError::Assignment)?;
    let pin = accept_direct_receipt(
        &attachment(),
        &reviewer,
        "checkout",
        4,
        &accepted(REVIEWER, SENDER, None),
    )?;
    assert_eq!(pin.original.as_str(), MESSAGE);
    assert_eq!(pin.reviewer.as_str(), REVIEWER);
    Ok(())
}

#[test]
fn refuses_queued_mismatched_or_reply_receipts() -> Result<(), TrustedPeerRunError> {
    let reviewer = reviewer().map_err(|_| TrustedPeerRunError::Assignment)?;
    let mut queued = accepted(REVIEWER, SENDER, None);
    queued.queued_until_ms = Some(1);
    assert_eq!(
        accept_direct_receipt(&attachment(), &reviewer, "checkout", 4, &queued),
        Err(TrustedPeerRunError::Run)
    );

    let empty = SendResponse::default();
    assert_eq!(
        accept_direct_receipt(&attachment(), &reviewer, "checkout", 4, &empty),
        Err(TrustedPeerRunError::Run)
    );

    for bad in [
        accepted(SENDER, SENDER, None),
        accepted(REVIEWER, REVIEWER, None),
        accepted(REVIEWER, SENDER, Some(MESSAGE)),
    ] {
        assert_eq!(
            accept_direct_receipt(&attachment(), &reviewer, "checkout", 4, &bad),
            Err(TrustedPeerRunError::Run)
        );
    }

    let valid = accepted(REVIEWER, SENDER, None);
    assert!(accept_direct_receipt(&attachment(), &reviewer, "other", 4, &valid).is_err());
    assert!(accept_direct_receipt(&attachment(), &reviewer, "checkout", 5, &valid).is_err());
    let mut missing_id = accepted(REVIEWER, SENDER, None);
    missing_id.message = MessageMetadata {
        message_id: None,
        ..(*missing_id.message).clone()
    }
    .into();
    assert_eq!(
        accept_direct_receipt(&attachment(), &reviewer, "checkout", 4, &missing_id),
        Err(TrustedPeerRunError::Run)
    );
    Ok(())
}

#[test]
fn replay_of_consumed_reply_never_waits_for_another_turn() {
    let sent = accepted(REVIEWER, SENDER, None);
    let mut status = StatusResponse {
        message: sent.message.clone(),
        status: Some(MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED.into()),
        ..Default::default()
    };
    // The original was acknowledged. Its reply may still be in flight.
    assert_eq!(require_pending(&sent, &status), Ok(()));
    status.managed_reply_id = Some("reply".into());
    assert_eq!(require_pending(&sent, &status), Err(TrustedPeerRunError::Run));
    status.managed_reply_acknowledged = Some(false);
    assert_eq!(require_pending(&sent, &status), Ok(()));
    status.managed_reply_acknowledged = Some(true);
    assert_eq!(
        require_pending(&sent, &status),
        Err(TrustedPeerRunError::ReplyAcknowledged)
    );
    status.message = accepted(SENDER, REVIEWER, None).message;
    assert_eq!(require_pending(&sent, &status), Err(TrustedPeerRunError::Run));
    status.message = sent.message.clone();
    status.status = Some(MessageStatus::MESSAGE_STATUS_CANCELLED.into());
    assert_eq!(require_pending(&sent, &status), Err(TrustedPeerRunError::Run));
}

#[test]
fn recovery_accepts_pending_unacked_managed_reply() -> Result<(), TrustedPeerRunError> {
    let reviewer = reviewer().map_err(|_| TrustedPeerRunError::Assignment)?;
    let (pin, reply) = accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &pending_status())?;
    assert_eq!(pin.original.as_str(), MESSAGE);
    assert_eq!(pin.reviewer.as_str(), REVIEWER);
    assert_eq!(reply.as_str(), REPLY);
    Ok(())
}

#[test]
fn recovery_refuses_mismatched_direct_identity() -> Result<(), TrustedPeerRunError> {
    let reviewer = reviewer().map_err(|_| TrustedPeerRunError::Assignment)?;
    for bad in [
        accepted(SENDER, SENDER, None),
        accepted(REVIEWER, REVIEWER, None),
        accepted(REVIEWER, SENDER, Some(MESSAGE)),
    ] {
        let status = StatusResponse {
            message: bad.message,
            status: Some(MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED.into()),
            managed_reply_id: Some(REPLY.into()),
            managed_reply_acknowledged: Some(false),
            ..Default::default()
        };
        assert_eq!(
            accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &status),
            Err(TrustedPeerRunError::Run)
        );
    }
    let valid = pending_status();
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "other", 4, &valid),
        Err(TrustedPeerRunError::Run)
    );
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "checkout", 5, &valid),
        Err(TrustedPeerRunError::Run)
    );
    Ok(())
}

#[test]
fn recovery_refuses_missing_or_malformed_managed_reply() -> Result<(), TrustedPeerRunError> {
    let reviewer = reviewer().map_err(|_| TrustedPeerRunError::Assignment)?;
    let mut missing = pending_status();
    missing.managed_reply_id = None;
    missing.managed_reply_acknowledged = None;
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &missing),
        Err(TrustedPeerRunError::Run)
    );

    let mut incomplete = pending_status();
    incomplete.managed_reply_acknowledged = None;
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &incomplete),
        Err(TrustedPeerRunError::Run)
    );

    let mut malformed = pending_status();
    malformed.managed_reply_id = Some("bad id".into());
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &malformed),
        Err(TrustedPeerRunError::Run)
    );

    let empty = StatusResponse::default();
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &empty),
        Err(TrustedPeerRunError::Run)
    );
    Ok(())
}

#[test]
fn recovery_refuses_consumed_queued_work_or_other_statuses() -> Result<(), TrustedPeerRunError> {
    let reviewer = reviewer().map_err(|_| TrustedPeerRunError::Assignment)?;
    let mut consumed = pending_status();
    consumed.managed_reply_acknowledged = Some(true);
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &consumed),
        Err(TrustedPeerRunError::ReplyAcknowledged)
    );

    let mut queued = pending_status();
    queued.queued_until_ms = Some(1);
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &queued),
        Err(TrustedPeerRunError::Run)
    );

    let mut work = pending_status();
    work.work_status = Some(PrivateWorkStatus::PRIVATE_WORK_STATUS_COMPLETED.into());
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &work),
        Err(TrustedPeerRunError::Run)
    );

    let mut batch = pending_status();
    batch.request_batch = PeerBatch::default().into();
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &batch),
        Err(TrustedPeerRunError::Run)
    );

    let mut cancelled = pending_status();
    cancelled.status = Some(MessageStatus::MESSAGE_STATUS_CANCELLED.into());
    assert_eq!(
        accept_recovery_receipt(&attachment(), &reviewer, "checkout", 4, &cancelled),
        Err(TrustedPeerRunError::Run)
    );
    Ok(())
}

fn recovery_target() -> TrustedTeamSessionRuntime {
    let mut target = mapping();
    target.caller_id = "remy".into();
    target.native_session_id = "session-remy".into();
    target
}

#[test]
fn direct_recovery_refuses_out_of_scope_runs() -> Result<(), TrustedPeerRunError> {
    let pin = DirectRecovery::for_session(&recovery_target(), "review-installed", 4)?;
    assert_eq!(pin.require_scope(&run()?), Ok(()));
    for field in ["team", "collaboration", "tenant"] {
        let mut other = recovery_target();
        match field {
            "team" => other.team_id = "other".into(),
            "collaboration" => other.collaboration_ref = "other".into(),
            _ => other.tenant_id = "other".into(),
        }
        let other_pin = DirectRecovery::for_session(&other, "review-installed", 4)?;
        assert_eq!(other_pin.require_scope(&run()?), Err(TrustedPeerRunError::Assignment));
    }
    Ok(())
}

#[test]
fn direct_assignment_shares_route_with_matching_receiver_pin() -> Result<(), TrustedPeerRunError> {
    let assignment = DirectAssignment::for_session(&recovery_target(), "review-installed", "task".into())?;
    let expected = ExpectedAssignment::for_session(&mapping())?;
    assert!(assignment.shares_route_with(&expected));
    assert!(!assignment.shares_route_with(&ExpectedAssignment::for_session(&recovery_target())?));

    for field in ["team", "collaboration", "tenant"] {
        let mut other = mapping();
        match field {
            "team" => other.team_id = "other".into(),
            "collaboration" => other.collaboration_ref = "other".into(),
            _ => other.tenant_id = "other".into(),
        }
        assert!(!assignment.shares_route_with(&ExpectedAssignment::for_session(&other)?));
    }
    Ok(())
}

#[test]
fn paired_routes_require_both_exact_peer_identities() -> Result<(), TrustedPeerRunError> {
    let sender = run()?.with_direct_assignment(DirectAssignment::for_session(
        &recovery_target(),
        "review-installed",
        "task".into(),
    )?)?;
    let recipient = |target, source| {
        TrustedPeerRun::new(target, "checkout_review", NonZeroU32::MIN)?
            .with_expected_assignment(ExpectedAssignment::for_session(&source)?)?
            .handoff_route()
    };
    let route = sender.handoff_route()?;
    assert!(route == recipient(recovery_target(), mapping())?);
    let mut other = recovery_target();
    other.native_session_id = "session-other".into();
    assert!(route != recipient(other, mapping())?);
    let mut other = mapping();
    other.installation_id = "other-installation".into();
    assert!(route != recipient(recovery_target(), other)?);
    assert!(run()?.handoff_route().is_err());
    Ok(())
}

#[test]
fn direct_recovery_enforces_content_size_bounds() {
    assert_eq!(
        DirectRecovery::for_session(&recovery_target(), "review-installed", 0).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    assert_eq!(
        DirectRecovery::for_session(&recovery_target(), "review-installed", MAX_MESSAGE_BYTES + 1).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    assert!(DirectRecovery::for_session(&recovery_target(), "review-installed", 1).is_ok());
    assert!(DirectRecovery::for_session(&recovery_target(), "review-installed", MAX_MESSAGE_BYTES).is_ok());
}

#[test]
fn direct_recovery_refuses_managed_reply_keys() {
    assert_eq!(
        DirectRecovery::for_session(&recovery_target(), "managed-reply-parent", 4).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    assert_eq!(
        DirectRecovery::for_session(&recovery_target(), "managed-reply-", 4).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    assert!(DirectRecovery::for_session(&recovery_target(), "review-installed", 4).is_ok());
}

#[test]
fn direct_recovery_debug_redacts_coordinates() -> Result<(), TrustedPeerRunError> {
    let text = "révision";
    let assignment = DirectAssignment::for_session(&recovery_target(), "review-installed", text.into())?;
    let pin = assignment.recovery();
    assert_eq!(format!("{pin:?}"), "DirectRecovery { .. }");
    assert_eq!(pin.content_size_bytes, text.len());
    let restored = DirectRecovery::for_session(&recovery_target(), "review-installed", text.len())?;
    assert_eq!(pin.reviewer(), restored.reviewer());
    assert_eq!(pin.key, restored.key);
    Ok(())
}
