use std::num::NonZeroU32;

use trogon_peer::{MessageId, PeerId};
use trogon_peer_context::PeerContext;
use trogon_team_nats::TrustedTeamSessionRuntime;
use trogonai_proto::peers::v1alpha1 as peer;

use super::{
    TrustedPeerRun, TrustedPeerRunError, confirm_then_ack, recovery_frame, require_plain_recovery,
    take_sender_for_recovery,
};
use crate::acp_turn::frame_prompt;
use crate::connector::ExpectedReply;

const REVIEWER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const REQUEST: &str = "mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm";
const REPLY: &str = "rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr";
const TEXT: &str = "review result";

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

#[allow(clippy::expect_used, reason = "fixed fixtures must be valid value objects")]
fn run() -> TrustedPeerRun {
    TrustedPeerRun::new(mapping(), "checkout_lead", NonZeroU32::MIN).expect("valid run")
}

fn lead() -> String {
    run().identity.peer_id().to_string()
}

#[allow(clippy::expect_used, reason = "fixed fixtures must be valid value objects")]
fn expected() -> ExpectedReply {
    ExpectedReply {
        original: MessageId::new(REQUEST).expect("fixed request"),
        reviewer: PeerId::parse(REVIEWER).expect("fixed reviewer"),
    }
}

fn attachment() -> peer::AttachmentRef {
    peer::AttachmentRef {
        peer_id: Some(lead()),
        connector_id: Some("connector".into()),
        generation: Some(1),
    }
}

fn matching_reply(
    reply_to: Option<&str>,
    message_id: &str,
    sender: &str,
    recipient: &str,
    collaboration: &str,
) -> peer::PreparedMessage {
    let mut message = peer::PreparedMessage {
        metadata: peer::MessageMetadata {
            message_id: Some(message_id.into()),
            reply_to_message_id: reply_to.map(str::to_owned),
            sender_peer_id: Some(sender.into()),
            recipient_peer_id: Some(recipient.into()),
            collaboration_ref: Some(collaboration.into()),
            content_size_bytes: u32::try_from(TEXT.len()).ok(),
            ..Default::default()
        }
        .into(),
        text: Some(TEXT.into()),
    };
    message
        .metadata
        .get_or_insert_default()
        .accepted_at
        .get_or_insert_default();
    message
}

fn prepared_response(messages: Vec<peer::PreparedMessage>) -> peer::PrepareBatchResponse {
    let message_ids = messages
        .iter()
        .filter_map(|message| message.metadata.message_id.clone())
        .collect::<Vec<_>>();
    let mut prepared = peer::PrepareBatchResponse {
        batch: peer::PeerBatch {
            batch_id: Some("batch_1".into()),
            message_ids,
            ..Default::default()
        }
        .into(),
        messages,
        ..Default::default()
    };
    prepared
        .batch
        .get_or_insert_default()
        .prepared_at
        .get_or_insert_default();
    prepared
}

fn matching_prepared() -> peer::PrepareBatchResponse {
    prepared_response(vec![matching_reply(
        Some(REQUEST),
        REPLY,
        REVIEWER,
        &lead(),
        "checkout",
    )])
}

#[test]
fn refuses_review_sender_pins_and_self() -> Result<(), TrustedPeerRunError> {
    let pin = expected();
    assert_eq!(require_plain_recovery(&run(), &pin), Ok(()));

    let self_pin = ExpectedReply {
        original: pin.original.clone(),
        reviewer: run().identity.peer_id().clone(),
    };
    assert_eq!(
        require_plain_recovery(&run(), &self_pin),
        Err(TrustedPeerRunError::Assignment)
    );

    let multi = TrustedPeerRun::new(
        mapping(),
        "checkout_lead",
        NonZeroU32::new(2).ok_or(TrustedPeerRunError::Assignment)?,
    )?;
    assert_eq!(
        require_plain_recovery(&multi, &pin),
        Err(TrustedPeerRunError::Assignment)
    );

    let pinned = run().with_expected_reply(pin.original.clone(), pin.reviewer.clone())?;
    assert_eq!(
        require_plain_recovery(&pinned, &pin),
        Err(TrustedPeerRunError::Assignment)
    );
    Ok(())
}

#[test]
fn confirm_only_reattachment_requires_a_status_lookup() -> Result<(), TrustedPeerRunError> {
    assert!(take_sender_for_recovery(&mut run()).is_err());
    let pin = expected();
    let mut pinned = run().with_expected_reply(pin.original, pin.reviewer)?;
    assert!(take_sender_for_recovery(&mut pinned).is_err());
    Ok(())
}

#[test]
fn status_reply_must_match_the_prepared_message_id() -> Result<(), TrustedPeerRunError> {
    let receipt = MessageId::new(REPLY).map_err(|_| TrustedPeerRunError::Run)?;
    let different = MessageId::new(OTHER).map_err(|_| TrustedPeerRunError::Run)?;
    let prepared = matching_prepared();
    assert!(recovery_frame(&run(), &expected(), &attachment(), &prepared, Some(&receipt)).is_ok());
    assert!(recovery_frame(&run(), &expected(), &attachment(), &prepared, Some(&different)).is_err());
    Ok(())
}

#[test]
fn confirm_only_reattachment_refuses_a_receiver_pin() -> Result<(), TrustedPeerRunError> {
    let reviewer = TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: "installation-remy".into(),
        native_session_id: "session-remy".into(),
        caller_id: "remy".into(),
        collaboration_ref: "checkout".into(),
    };
    let mut receiver = run().with_expected_assignment(crate::ExpectedAssignment::for_session(&reviewer)?)?;
    assert_eq!(
        take_sender_for_recovery(&mut receiver).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    Ok(())
}

#[test]
fn confirm_only_reattachment_accepts_a_direct_assignment_pin() -> Result<(), TrustedPeerRunError> {
    let reviewer = TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: "installation-remy".into(),
        native_session_id: "session-remy".into(),
        caller_id: "remy".into(),
        collaboration_ref: "checkout".into(),
    };
    let assignment = crate::DirectAssignment::for_session(&reviewer, "review-installed", "task".into())?;
    let mut pinned = run().with_direct_assignment(assignment)?;
    take_sender_for_recovery(&mut pinned)?;
    assert!(pinned.sender.is_none());
    Ok(())
}

#[test]
fn accepts_exact_prepared_singleton_and_frames_it() -> Result<(), TrustedPeerRunError> {
    let prepared = matching_prepared();
    let (batch, frame) = recovery_frame(&run(), &expected(), &attachment(), &prepared, None)?;
    assert_eq!(batch.message_ids, [REPLY]);
    let rendered = PeerContext::render(
        &peer::PeerBatch {
            message_ids: vec![REPLY.into()],
            ..batch.clone()
        },
        std::slice::from_ref(&prepared.messages[0]),
    )
    .map_err(|_| TrustedPeerRunError::Run)?;
    assert_eq!(frame, frame_prompt(rendered.as_str()));
    Ok(())
}

#[test]
fn wrong_pins_never_yield_an_ackable_batch() {
    let attachment = attachment();
    let pin = expected();
    let lead = lead();
    for prepared in [
        prepared_response(vec![matching_reply(Some(OTHER), REPLY, REVIEWER, &lead, "checkout")]),
        prepared_response(vec![matching_reply(Some(REQUEST), REPLY, OTHER, &lead, "checkout")]),
        prepared_response(vec![matching_reply(
            Some(REQUEST),
            REPLY,
            REVIEWER,
            REVIEWER,
            "checkout",
        )]),
        prepared_response(vec![matching_reply(Some(REQUEST), REPLY, REVIEWER, &lead, "other")]),
        prepared_response(vec![
            matching_reply(Some(REQUEST), REPLY, REVIEWER, &lead, "checkout"),
            matching_reply(Some(REQUEST), OTHER, REVIEWER, &lead, "checkout"),
        ]),
        peer::PrepareBatchResponse::default(),
    ] {
        assert!(
            recovery_frame(&run(), &pin, &attachment, &prepared, None).is_err(),
            "{prepared:?}"
        );
    }

    let mut acknowledged = matching_prepared();
    acknowledged
        .batch
        .get_or_insert_default()
        .acknowledged_at
        .get_or_insert_default();
    assert_eq!(
        recovery_frame(&run(), &pin, &attachment, &acknowledged, None),
        Err(TrustedPeerRunError::Run)
    );
}

#[tokio::test]
async fn acknowledgment_requires_successful_confirmation_of_the_exact_frame() -> Result<(), TrustedPeerRunError> {
    for approved in [false, true] {
        let prepared = matching_prepared();
        let (_, frame) = recovery_frame(&run(), &expected(), &attachment(), &prepared, None)?;
        let mut acknowledged = false;
        let result = confirm_then_ack(
            frame.clone(),
            async |observed| {
                assert_eq!(observed, frame);
                approved.then_some(()).ok_or(TrustedPeerRunError::Run)
            },
            async || {
                acknowledged = true;
                Ok(())
            },
        )
        .await;
        assert_eq!(result.is_ok(), approved);
        assert_eq!(acknowledged, approved);
    }
    Ok(())
}
