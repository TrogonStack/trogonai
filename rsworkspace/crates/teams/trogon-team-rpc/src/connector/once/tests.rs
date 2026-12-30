use std::time::Duration;

use buffa::Enumeration as _;
use grpc_nats_micro::{
    ContentType, ServiceFault,
    status_codec::{Outcome, decode_reply, encode_reply},
};

use super::*;
use trogonai_proto::google::rpc::Code;

const REVIEWER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LEAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const REQUEST: &str = "mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm";
const REPLY: &str = "rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr";
const OTHER: &str = "ssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssssss";

fn attachment() -> peer::AttachmentRef {
    peer::AttachmentRef {
        peer_id: Some(REVIEWER.into()),
        ..Default::default()
    }
}

fn sender_attachment() -> peer::AttachmentRef {
    peer::AttachmentRef {
        peer_id: Some(LEAD.into()),
        ..Default::default()
    }
}

fn matching_reply(reply_to: Option<&str>, message_id: &str, sender: &str, recipient: &str) -> peer::PreparedMessage {
    peer::PreparedMessage {
        metadata: peer::MessageMetadata {
            message_id: Some(message_id.into()),
            reply_to_message_id: reply_to.map(str::to_owned),
            sender_peer_id: Some(sender.into()),
            recipient_peer_id: Some(recipient.into()),
            ..Default::default()
        }
        .into(),
        text: Some("review result".into()),
    }
}

fn prepared_response(messages: Vec<peer::PreparedMessage>) -> peer::PrepareBatchResponse {
    let message_ids = messages
        .iter()
        .filter_map(|message| message.metadata.message_id.clone())
        .collect::<Vec<_>>();
    peer::PrepareBatchResponse {
        batch: peer::PeerBatch {
            batch_id: Some("batch_1".into()),
            message_ids,
            ..Default::default()
        }
        .into(),
        messages,
        ..Default::default()
    }
}

#[test]
fn expected_reply_accepts_the_pinned_singleton() -> Result<()> {
    let prepared = prepared_response(vec![matching_reply(Some(REQUEST), REPLY, REVIEWER, LEAD)]);
    let (batch, message) = ExpectedReply::parse(REQUEST, REVIEWER)?.accept_prepared(&sender_attachment(), &prepared)?;
    assert_eq!(batch.message_ids, [REPLY]);
    assert_eq!(message.metadata.message_id.as_deref(), Some(REPLY));
    assert_eq!(message.metadata.reply_to_message_id.as_deref(), Some(REQUEST));
    assert_eq!(message.metadata.sender_peer_id.as_deref(), Some(REVIEWER));
    assert_eq!(message.metadata.recipient_peer_id.as_deref(), Some(LEAD));
    Ok(())
}

#[test]
fn expected_reply_rejects_mismatched_or_mixed_batches_before_side_effects() -> Result<()> {
    let pin = ExpectedReply::parse(REQUEST, REVIEWER)?;
    let attachment = sender_attachment();
    for messages in [
        vec![matching_reply(Some(REQUEST), "", REVIEWER, LEAD)],
        vec![matching_reply(Some(OTHER), REPLY, REVIEWER, LEAD)],
        vec![matching_reply(None, REPLY, REVIEWER, LEAD)],
        vec![matching_reply(Some(REQUEST), REPLY, LEAD, LEAD)],
        vec![matching_reply(Some(REQUEST), REPLY, REVIEWER, REVIEWER)],
        vec![
            matching_reply(Some(REQUEST), REPLY, REVIEWER, LEAD),
            matching_reply(Some(REQUEST), OTHER, REVIEWER, LEAD),
        ],
    ] {
        assert!(pin.accept_prepared(&attachment, &prepared_response(messages)).is_err());
    }

    let mut acknowledged = prepared_response(vec![matching_reply(Some(REQUEST), REPLY, REVIEWER, LEAD)]);
    acknowledged
        .batch
        .get_or_insert_default()
        .acknowledged_at
        .get_or_insert_default();
    assert!(pin.accept_prepared(&attachment, &acknowledged).is_err());

    let mut empty = prepared_response(vec![matching_reply(Some(REQUEST), REPLY, REVIEWER, LEAD)]);
    empty.messages.clear();
    empty.batch.get_or_insert_default().message_ids.clear();
    assert!(pin.accept_prepared(&attachment, &empty).is_err());
    Ok(())
}

fn matching_assignment(
    message_id: &str,
    sender: &str,
    recipient: &str,
    collaboration: Option<&str>,
) -> peer::PreparedMessage {
    peer::PreparedMessage {
        metadata: peer::MessageMetadata {
            message_id: Some(message_id.into()),
            reply_to_message_id: None,
            sender_peer_id: Some(sender.into()),
            recipient_peer_id: Some(recipient.into()),
            collaboration_ref: collaboration.map(str::to_owned),
            ..Default::default()
        }
        .into(),
        text: Some("assignment".into()),
    }
}

fn expected_assignment() -> Result<ExpectedAssignment> {
    Ok(ExpectedAssignment {
        sender: PeerId::parse(LEAD)?,
        collaboration: "checkout".into(),
        tenant: "demo".into(),
        team: "checkout".into(),
    })
}

#[test]
fn expected_assignment_accepts_the_pinned_original_singleton() -> Result<()> {
    let prepared = prepared_response(vec![matching_assignment(REQUEST, LEAD, REVIEWER, Some("checkout"))]);
    let (batch, message) = expected_assignment()?.accept_prepared(&attachment(), &prepared)?;
    assert_eq!(batch.message_ids, [REQUEST]);
    assert_eq!(message.metadata.message_id.as_deref(), Some(REQUEST));
    assert!(message.metadata.reply_to_message_id.is_none());
    assert_eq!(message.metadata.sender_peer_id.as_deref(), Some(LEAD));
    assert_eq!(message.metadata.recipient_peer_id.as_deref(), Some(REVIEWER));
    assert_eq!(message.metadata.collaboration_ref.as_deref(), Some("checkout"));
    Ok(())
}

#[test]
fn expected_assignment_rejects_mismatched_or_mixed_batches_before_side_effects() -> Result<()> {
    let pin = expected_assignment()?;
    let attachment = attachment();
    for messages in [
        vec![matching_assignment("", LEAD, REVIEWER, Some("checkout"))],
        vec![matching_assignment(REQUEST, REVIEWER, REVIEWER, Some("checkout"))],
        vec![matching_assignment(REQUEST, LEAD, LEAD, Some("checkout"))],
        vec![matching_assignment(REQUEST, LEAD, REVIEWER, Some("other"))],
        vec![matching_assignment(REQUEST, LEAD, REVIEWER, None)],
        vec![matching_reply(Some(REQUEST), REPLY, LEAD, REVIEWER)],
        vec![
            matching_assignment(REQUEST, LEAD, REVIEWER, Some("checkout")),
            matching_assignment(OTHER, LEAD, REVIEWER, Some("checkout")),
        ],
    ] {
        assert!(pin.accept_prepared(&attachment, &prepared_response(messages)).is_err());
    }

    let mut reply_to = prepared_response(vec![matching_assignment(REQUEST, LEAD, REVIEWER, Some("checkout"))]);
    reply_to.messages[0]
        .metadata
        .get_or_insert_default()
        .reply_to_message_id = Some(OTHER.into());
    assert!(OnceMode::Unpinned.accept_prepared(&attachment, &reply_to).is_err());
    assert!(pin.accept_prepared(&attachment, &reply_to).is_err());

    let mut acknowledged = prepared_response(vec![matching_assignment(REQUEST, LEAD, REVIEWER, Some("checkout"))]);
    acknowledged
        .batch
        .get_or_insert_default()
        .acknowledged_at
        .get_or_insert_default();
    assert!(pin.accept_prepared(&attachment, &acknowledged).is_err());

    let mut empty = prepared_response(vec![matching_assignment(REQUEST, LEAD, REVIEWER, Some("checkout"))]);
    empty.messages.clear();
    empty.batch.get_or_insert_default().message_ids.clear();
    assert!(pin.accept_prepared(&attachment, &empty).is_err());
    Ok(())
}

#[test]
fn expected_post_accepts_the_pinned_original_singleton() -> Result<()> {
    let prepared = prepared_response(vec![matching_assignment(REQUEST, LEAD, REVIEWER, None)]);
    let pin = OnceMode::ExpectedPost {
        handoff: &MessageId::new(REQUEST)?,
        sender: &PeerId::parse(LEAD)?,
    };
    let (batch, message) = pin.accept_prepared(&attachment(), &prepared)?;
    assert_eq!(batch.message_ids, [REQUEST]);
    assert_eq!(message.metadata.message_id.as_deref(), Some(REQUEST));
    assert!(message.metadata.reply_to_message_id.is_none());
    assert_eq!(message.metadata.sender_peer_id.as_deref(), Some(LEAD));
    assert_eq!(message.metadata.recipient_peer_id.as_deref(), Some(REVIEWER));
    Ok(())
}

#[test]
fn expected_post_rejects_mismatched_or_mixed_batches_before_side_effects() -> Result<()> {
    let pin = OnceMode::ExpectedPost {
        handoff: &MessageId::new(REQUEST)?,
        sender: &PeerId::parse(LEAD)?,
    };
    let attachment = attachment();
    for messages in [
        vec![matching_assignment("", LEAD, REVIEWER, None)],
        vec![matching_assignment(OTHER, LEAD, REVIEWER, None)],
        vec![matching_assignment(REQUEST, REVIEWER, REVIEWER, None)],
        vec![matching_assignment(REQUEST, LEAD, LEAD, None)],
        vec![matching_reply(Some(REQUEST), REPLY, LEAD, REVIEWER)],
        vec![
            matching_assignment(REQUEST, LEAD, REVIEWER, None),
            matching_assignment(OTHER, LEAD, REVIEWER, None),
        ],
    ] {
        assert!(pin.accept_prepared(&attachment, &prepared_response(messages)).is_err());
    }

    let mut reply_to = prepared_response(vec![matching_assignment(REQUEST, LEAD, REVIEWER, None)]);
    reply_to.messages[0]
        .metadata
        .get_or_insert_default()
        .reply_to_message_id = Some(OTHER.into());
    assert!(pin.accept_prepared(&attachment, &reply_to).is_err());

    let mut acknowledged = prepared_response(vec![matching_assignment(REQUEST, LEAD, REVIEWER, None)]);
    acknowledged
        .batch
        .get_or_insert_default()
        .acknowledged_at
        .get_or_insert_default();
    assert!(pin.accept_prepared(&attachment, &acknowledged).is_err());

    let mut empty = prepared_response(vec![matching_assignment(REQUEST, LEAD, REVIEWER, None)]);
    empty.messages.clear();
    empty.batch.get_or_insert_default().message_ids.clear();
    assert!(pin.accept_prepared(&attachment, &empty).is_err());

    Ok(())
}

fn receipt(
    status: peer::MessageStatus,
    reply_id: &str,
    request_id: &str,
    sender: &str,
    recipient: &str,
) -> peer::StatusResponse {
    peer::StatusResponse {
        message: peer::MessageMetadata {
            message_id: Some(reply_id.into()),
            sender_peer_id: Some(sender.into()),
            recipient_peer_id: Some(recipient.into()),
            reply_to_message_id: Some(request_id.into()),
            ..Default::default()
        }
        .into(),
        status: Some(status.into()),
        ..Default::default()
    }
}

fn acknowledged() -> peer::StatusResponse {
    receipt(
        peer::MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED,
        REPLY,
        REQUEST,
        REVIEWER,
        LEAD,
    )
}

#[test]
fn application_acknowledged_is_terminal_success() -> Result<()> {
    assert!(managed_reply_acknowledged(
        &acknowledged(),
        &attachment(),
        REQUEST,
        REPLY,
        LEAD,
    )?);
    Ok(())
}

#[test]
fn in_flight_statuses_keep_waiting() -> Result<()> {
    for status in [
        peer::MessageStatus::MESSAGE_STATUS_ACCEPTED,
        peer::MessageStatus::MESSAGE_STATUS_INTAKE_RECORDED,
        peer::MessageStatus::MESSAGE_STATUS_BATCH_PREPARED,
    ] {
        assert!(!managed_reply_acknowledged(
            &receipt(status, REPLY, REQUEST, REVIEWER, LEAD),
            &attachment(),
            REQUEST,
            REPLY,
            LEAD,
        )?);
    }
    Ok(())
}

#[test]
fn terminal_loss_statuses_fail_closed() {
    for status in [
        peer::MessageStatus::MESSAGE_STATUS_EXPIRED,
        peer::MessageStatus::MESSAGE_STATUS_UNAVAILABLE,
        peer::MessageStatus::MESSAGE_STATUS_CANCELLED,
        peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED,
        peer::MessageStatus::MESSAGE_STATUS_UNSPECIFIED,
    ] {
        assert!(
            managed_reply_acknowledged(
                &receipt(status, REPLY, REQUEST, REVIEWER, LEAD),
                &attachment(),
                REQUEST,
                REPLY,
                LEAD,
            )
            .is_err(),
            "{status:?}"
        );
    }
}

#[test]
fn rejects_reply_id_direction_or_request_substitution() {
    for (id, request, sender, recipient) in [
        (OTHER, REQUEST, REVIEWER, LEAD),
        (REPLY, OTHER, REVIEWER, LEAD),
        (REPLY, REQUEST, LEAD, LEAD),
        (REPLY, REQUEST, REVIEWER, REVIEWER),
    ] {
        let saved = receipt(
            peer::MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED,
            id,
            request,
            sender,
            recipient,
        );
        assert!(managed_reply_acknowledged(&saved, &attachment(), REQUEST, REPLY, LEAD).is_err());
    }

    let mut queued = acknowledged();
    queued.queued_until_ms = Some(1);
    assert!(managed_reply_acknowledged(&queued, &attachment(), REQUEST, REPLY, LEAD).is_err());

    let mut ambiguous = acknowledged();
    ambiguous.managed_reply_id = Some(REPLY.into());
    ambiguous.managed_reply_acknowledged = Some(true);
    assert!(managed_reply_acknowledged(&ambiguous, &attachment(), REQUEST, REPLY, LEAD).is_err());
}

#[test]
fn missing_message_or_status_never_confirms_delivery() {
    let mut saved = acknowledged();
    saved.message = Default::default();
    assert!(managed_reply_acknowledged(&saved, &attachment(), REQUEST, REPLY, LEAD).is_err());
    let mut saved = acknowledged();
    saved.status = None;
    assert!(managed_reply_acknowledged(&saved, &attachment(), REQUEST, REPLY, LEAD).is_err());
}

fn status_error(code: Code) -> Result<PeerRpcClientError> {
    let fault = ServiceFault::new(trogonai_proto::google::rpc::Status {
        code: code.to_i32(),
        ..Default::default()
    })?;
    let wire = encode_reply(Outcome::Error(fault), ContentType::Protobuf)?;
    let error = decode_reply::<peer::StatusResponse>(Some(&wire.headers), &wire.body, ContentType::Protobuf)
        .err()
        .ok_or_else(|| anyhow!("expected service error"))?;
    Ok(error.into())
}

#[tokio::test]
async fn one_shot_renewal_retries_only_undelivered_committed_replies() -> Result<()> {
    let transport =
        |kind| PeerRpcClientError::Request(PeerRequestError::Transport(async_nats::RequestError::new(kind)));
    let absent = || transport(async_nats::RequestErrorKind::NoResponders);
    for (committed, fault, expected) in [
        (false, absent(), 1),
        (true, transport(async_nats::RequestErrorKind::TimedOut), 1),
        (true, status_error(Code::PERMISSION_DENIED)?, 1),
        (true, status_error(Code::UNAVAILABLE)?, 1),
        (true, absent(), 2),
    ] {
        let mut fault = Some(fault);
        let mut calls = 0;
        let result = renew_once(&AtomicBool::new(committed), async || {
            calls += 1;
            match fault.take() {
                Some(error) => Err(error),
                None => Ok(peer::HeartbeatResponse::default()),
            }
        })
        .await;
        assert_eq!(calls, expected);
        assert_eq!(result.is_ok(), expected == 2);
    }
    let mut calls = 0;
    let committed = AtomicBool::new(false);
    renew_once(&committed, async || {
        calls += 1;
        committed.store(true, Ordering::Relaxed);
        if calls < 3 {
            Err(absent())
        } else {
            Ok(peer::HeartbeatResponse::default())
        }
    })
    .await?;
    assert_eq!(calls, 3);
    let result = timeout(3 * HEARTBEAT, renew_once(&committed, async || Err(absent()))).await?;
    assert!(result.is_err());
    Ok(())
}

#[tokio::test]
async fn one_shot_delivery_retries_transient_receipt_loss_but_never_denial() -> Result<()> {
    for (code, success, expected) in [(Code::UNAVAILABLE, true, 2), (Code::PERMISSION_DENIED, false, 1)] {
        let mut attempts = 0;
        let mut fault = Some(status_error(code)?);
        let result = await_receipt(&attachment(), REQUEST, REPLY, LEAD, async || {
            attempts += 1;
            match fault.take() {
                Some(error) => Err(error),
                None => Ok(acknowledged()),
            }
        })
        .await;
        assert_eq!(result.is_ok(), success);
        assert_eq!(attempts, expected);
    }
    Ok(())
}

fn present() -> peer::RosterResponse {
    peer::RosterResponse {
        peers: vec![peer::PeerPresence {
            peer_id: Some(REVIEWER.into()),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn page(next: Option<&str>) -> peer::RosterResponse {
    peer::RosterResponse {
        next_page_token: next.map(str::to_owned),
        ..Default::default()
    }
}

#[tokio::test]
async fn startup_requires_autonomous_delivery_from_the_pinned_receiver() -> Result<()> {
    let reviewer = PeerId::parse(REVIEWER)?;
    let mut ready = present();
    ready.peers[0].delivery_capability =
        Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE.into());
    let mut other = ready.clone();
    other.peers[0].peer_id = Some(LEAD.into());
    other.peers[0].display_name = Some(REVIEWER.into());
    let mut pages = vec![ready, other, present()];
    wait_for_reviewer(&reviewer, Visibility::Autonomous, async |_| {
        pages.pop().ok_or_else(|| anyhow!("extra roster read"))
    })
    .await?;
    assert!(pages.is_empty());
    Ok(())
}

#[tokio::test]
async fn presence_waits_until_reviewer_is_sighted_before_ack() -> Result<()> {
    let reviewer = PeerId::parse(REVIEWER)?;
    let mut pages = vec![present(), page(None), page(Some(&"1".repeat(64)))];
    let mut seen = Vec::new();
    wait_for_reviewer(&reviewer, Visibility::Present, async |token| {
        seen.push(token);
        pages.pop().ok_or_else(|| anyhow!("extra roster read"))
    })
    .await?;
    assert_eq!(seen, [None, Some("1".repeat(64)), None]);
    Ok(())
}

#[tokio::test]
async fn departure_releases_on_first_complete_absence_after_prior_sighting() -> Result<()> {
    let reviewer = PeerId::parse(REVIEWER)?;
    // Pre-ACK sighting already happened. The first empty post-ACK scan must
    // release even when the reviewer left immediately after reading the receipt.
    let mut seen = Vec::new();
    wait_for_reviewer(&reviewer, Visibility::Absent, async |token| {
        seen.push(token);
        Ok(page(None))
    })
    .await?;
    assert_eq!(seen, [None]);
    Ok(())
}

#[tokio::test]
async fn sender_keeps_binding_through_reviewers_final_receipt_read() -> Result<()> {
    let reviewer = PeerId::parse(REVIEWER)?;
    let mut pages = vec![page(None), present(), present()];
    let mut seen = Vec::new();
    wait_for_reviewer(&reviewer, Visibility::Absent, async |token| {
        seen.push(token);
        pages.pop().ok_or_else(|| anyhow!("extra roster read"))
    })
    .await?;
    assert_eq!(seen, [None, None, None]);
    Ok(())
}

#[tokio::test]
async fn roster_scan_rejects_a_stalled_cursor() -> Result<()> {
    let reviewer = PeerId::parse(REVIEWER)?;
    let stalled = "1".repeat(64);
    let error = reviewer_on_roster(&reviewer, async |_| Ok(page(Some(&stalled))))
        .await
        .err()
        .ok_or_else(|| anyhow!("expected stalled cursor rejection"))?;
    assert!(error.to_string().contains("roster did not advance"));
    Ok(())
}

#[tokio::test]
async fn roster_scan_rejects_an_unbounded_page_walk() -> Result<()> {
    let reviewer = PeerId::parse(REVIEWER)?;
    let mut page_index = 0u128;
    let error = reviewer_on_roster(&reviewer, async |_| {
        page_index += 1;
        let next = format!("{page_index:0>64x}");
        Ok(page(Some(&next)))
    })
    .await
    .err()
    .ok_or_else(|| anyhow!("expected page bound rejection"))?;
    assert!(error.to_string().contains("roster exceeded page bound"));
    assert_eq!(page_index, ROSTER_PAGE_BOUND as u128 + 1);
    Ok(())
}

#[tokio::test]
async fn reply_modes_expire_without_a_matching_presentation() -> Result<()> {
    let pin = ExpectedReply::parse(REQUEST, REVIEWER)?;
    for mode in [OnceMode::CliReply(&pin), OnceMode::OwnedReply(&pin)] {
        let started = Instant::now();
        let end = mode
            .presentation_deadline()
            .ok_or_else(|| anyhow!("missing deadline"))?;
        assert!(end >= started + TURN_TIMEOUT && end <= Instant::now() + TURN_TIMEOUT);
        let mut ticks = interval(Duration::from_millis(1));
        let deadline = Some(Instant::now() + Duration::from_millis(20));
        let wait = wait_for_presentation(&mut ticks, deadline, async || Ok(None));
        let result = timeout(Duration::from_secs(2), wait).await?;
        assert!(matches!(result, Err(error) if error.to_string() == "expected reply timed out"));

        // Even an immediately available batch cannot start a turn on a
        // capacity retry that has already exhausted the original deadline.
        let retry = wait_for_presentation(&mut ticks, deadline, async || {
            Ok(Some(prepared_response(vec![matching_reply(
                Some(REQUEST),
                REPLY,
                REVIEWER,
                LEAD,
            )])))
        })
        .await;
        assert!(matches!(retry, Err(error) if error.to_string() == "expected reply timed out"));
    }
    Ok(())
}

#[tokio::test]
async fn reply_wait_bounds_an_unresponsive_prepare() -> Result<()> {
    let mut ticks = interval(POLL);
    let deadline = Some(Instant::now() + Duration::from_millis(20));
    let wait = wait_for_presentation(&mut ticks, deadline, async || std::future::pending().await);
    let result = timeout(Duration::from_secs(2), wait).await?;
    assert!(matches!(result, Err(error) if error.to_string() == "expected reply timed out"));
    Ok(())
}

#[tokio::test]
async fn reply_wait_skips_empty_polls_and_returns_the_first_batch_for_validation() -> Result<()> {
    let pin = ExpectedReply::parse(REQUEST, REVIEWER)?;
    let mode = OnceMode::CliReply(&pin);
    let mut polls = 0;
    let mut ticks = interval(Duration::from_millis(1));
    let prepared = wait_for_presentation(&mut ticks, mode.presentation_deadline(), async || {
        polls += 1;
        match polls {
            1 => Ok(None),
            2 => Ok(Some(peer::PrepareBatchResponse::default())),
            _ => Ok(Some(prepared_response(vec![matching_reply(
                Some(REQUEST),
                REPLY,
                REVIEWER,
                LEAD,
            )]))),
        }
    })
    .await?;
    assert_eq!(polls, 3);
    let (batch, _) = mode.accept_prepared(&sender_attachment(), &prepared)?;
    assert_eq!(batch.message_ids, [REPLY]);
    Ok(())
}

#[test]
fn original_assignment_workers_have_no_presentation_deadline() -> Result<()> {
    let pin = expected_assignment()?;
    assert_eq!(OnceMode::Unpinned.presentation_deadline(), None);
    assert_eq!(OnceMode::ExpectedAssignment { pin: &pin }.presentation_deadline(), None);
    Ok(())
}
