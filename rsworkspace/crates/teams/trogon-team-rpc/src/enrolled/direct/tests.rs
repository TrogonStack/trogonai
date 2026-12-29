use std::num::NonZeroU32;

use trogon_peer::{IdempotencyKey, MessageId, PeerId, PeerValueError};
use trogon_peer_context::MAX_MESSAGE_BYTES;
use trogon_team_nats::TrustedTeamSessionRuntime;
use trogonai_proto::peers::v1alpha1::{AttachmentRef, MessageMetadata, MessageStatus, SendResponse, StatusResponse};

use super::{
    DirectAssignment, TrustedPeerRun, TrustedPeerRunError, accept_direct_receipt, require_assignment_text,
    require_direct_key, require_pending,
};

const SENDER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REVIEWER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MESSAGE: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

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
    let pinned = run()?.with_expected_reply(original, request.reviewer.clone())?;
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
