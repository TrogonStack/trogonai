use super::*;
use trogonai_proto::peers::v1alpha1 as peer;

fn project(response: StatusResponse, caller: &PeerId) -> Result<serde_json::Value> {
    Ok(serde_json::to_value(receipt(response, caller)?)?)
}

fn message_id() -> String {
    "m".repeat(64)
}

fn accepted(status: peer::MessageStatus, sender: &PeerId, id: Option<String>) -> peer::StatusResponse {
    peer::StatusResponse {
        message: peer::MessageMetadata {
            message_id: id,
            sender_peer_id: Some(sender.to_string()),
            ..Default::default()
        }
        .into(),
        status: Some(status.into()),
        queued_until_ms: None,
        ..Default::default()
    }
}

fn queued(status: peer::MessageStatus, until: Option<u64>) -> peer::StatusResponse {
    peer::StatusResponse {
        status: Some(status.into()),
        queued_until_ms: until,
        ..Default::default()
    }
}

#[test]
fn request_key_rejects_reserved_and_empty_values() {
    assert!(request_key("checkout-1").is_ok());
    assert!(request_key("").is_err());
    assert!(request_key("managed-reply-1").is_err());
    assert!(request_key("managed-reply-parent").is_err());
    assert!(request_key("cycle-review-implementation").is_err());
}

#[test]
fn queued_receipt_projects_deadline_without_message_details() -> Result<()> {
    let caller = PeerId::parse("a".repeat(64))?;
    let until = 1_700_000_000_000;
    let document = project(
        queued(peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED, Some(until)),
        &caller,
    )?;
    assert_eq!(document["status"], "queued");
    assert_eq!(document["queued_until_ms"], until);
    assert_eq!(document.as_object().map(|row| row.len()), Some(2));

    let expired = project(
        queued(peer::MessageStatus::MESSAGE_STATUS_EXPIRED, Some(until)),
        &caller,
    )?;
    assert_eq!(expired["status"], "queue_expired");
    assert_eq!(expired["queued_until_ms"], until);
    assert_eq!(expired.as_object().map(|row| row.len()), Some(2));
    Ok(())
}

#[test]
fn accepted_message_projects_lowercase_status_and_id_for_caller() -> Result<()> {
    let caller = PeerId::parse("a".repeat(64))?;
    let id = message_id();
    let cases = [
        (peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, "accepted"),
        (peer::MessageStatus::MESSAGE_STATUS_INTAKE_RECORDED, "intake_recorded"),
        (peer::MessageStatus::MESSAGE_STATUS_BATCH_PREPARED, "batch_prepared"),
        (
            peer::MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED,
            "application_acknowledged",
        ),
        (peer::MessageStatus::MESSAGE_STATUS_EXPIRED, "expired"),
        (peer::MessageStatus::MESSAGE_STATUS_UNAVAILABLE, "unavailable"),
        (peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED, "unresolved"),
        (peer::MessageStatus::MESSAGE_STATUS_CANCELLED, "cancelled"),
    ];
    for (status, label) in cases {
        let document = project(accepted(status, &caller, Some(id.clone())), &caller)?;
        assert_eq!(document["status"], label);
        assert_eq!(document["message_id"], id);
        assert!(document.get("work_status").is_none());
        assert!(document.get("reserved_turns").is_none());
        assert!(document.get("turn_limit").is_none());
        assert_eq!(document.as_object().map(|row| row.len()), Some(2));
    }
    Ok(())
}

#[test]
fn accepted_message_projects_optional_work_status() -> Result<()> {
    let caller = PeerId::parse("a".repeat(64))?;
    let id = message_id();
    let cases = [
        (peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_OFFERED, "offered"),
        (peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_CLAIMED, "claimed"),
        (
            peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_LEASE_EXPIRED,
            "lease_expired",
        ),
        (peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_COMPLETED, "completed"),
        (peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_CANCELLED, "cancelled"),
        (
            peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_RETRIES_EXHAUSTED,
            "retries_exhausted",
        ),
        (
            peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_DELIVERY_FAILED,
            "delivery_failed",
        ),
    ];
    for (work_status, label) in cases {
        let mut response = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id.clone()));
        response.work_status = Some(work_status.into());
        let document = project(response, &caller)?;
        assert_eq!(document["status"], "accepted");
        assert_eq!(document["message_id"], id);
        assert_eq!(document["work_status"], label);
        assert!(document.get("reserved_turns").is_none());
        assert!(document.get("turn_limit").is_none());
        assert_eq!(document.as_object().map(|row| row.len()), Some(3));
    }
    Ok(())
}

#[test]
fn accepted_message_projects_verified_turn_usage_including_zero() -> Result<()> {
    let caller = PeerId::parse("a".repeat(64))?;
    let id = message_id();
    let cases = [(0, 3), (1, 3), (3, 3), (0, 1)];
    for (reserved, limit) in cases {
        let mut response = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id.clone()));
        response.reserved_turns = Some(reserved);
        response.turn_limit = Some(limit);
        let document = project(response, &caller)?;
        assert_eq!(document["status"], "accepted");
        assert_eq!(document["message_id"], id);
        assert_eq!(document["reserved_turns"], reserved);
        assert_eq!(document["turn_limit"], limit);
        assert!(document.get("work_status").is_none());
        assert_eq!(document.as_object().map(|row| row.len()), Some(4));
    }

    let mut with_work = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id.clone()));
    with_work.work_status = Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_CLAIMED.into());
    with_work.reserved_turns = Some(2);
    with_work.turn_limit = Some(3);
    let document = project(with_work, &caller)?;
    assert_eq!(document["work_status"], "claimed");
    assert_eq!(document["reserved_turns"], 2);
    assert_eq!(document["turn_limit"], 3);
    assert_eq!(document.as_object().map(|row| row.len()), Some(5));
    Ok(())
}

#[test]
fn omits_absent_turn_usage_without_inventing_counts() -> Result<()> {
    let caller = PeerId::parse("a".repeat(64))?;
    let document = project(
        accepted(
            peer::MessageStatus::MESSAGE_STATUS_ACCEPTED,
            &caller,
            Some(message_id()),
        ),
        &caller,
    )?;
    assert!(document.get("reserved_turns").is_none());
    assert!(document.get("turn_limit").is_none());
    Ok(())
}

#[test]
fn rejects_incomplete_or_invalid_turn_usage() -> Result<()> {
    let caller = PeerId::parse("a".repeat(64))?;
    let id = message_id();

    let mut reserved_only = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id.clone()));
    reserved_only.reserved_turns = Some(1);
    assert!(project(reserved_only, &caller).is_err());

    let mut limit_only = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id.clone()));
    limit_only.turn_limit = Some(3);
    assert!(project(limit_only, &caller).is_err());

    let mut zero_limit = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id.clone()));
    zero_limit.reserved_turns = Some(0);
    zero_limit.turn_limit = Some(0);
    assert!(project(zero_limit, &caller).is_err());

    let mut above_limit = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id));
    above_limit.reserved_turns = Some(4);
    above_limit.turn_limit = Some(3);
    assert!(project(above_limit, &caller).is_err());

    let mut reply = accepted(
        peer::MessageStatus::MESSAGE_STATUS_ACCEPTED,
        &caller,
        Some(message_id()),
    );
    reply.message.get_or_insert_default().reply_to_message_id = Some(message_id());
    reply.reserved_turns = Some(0);
    reply.turn_limit = Some(3);
    assert!(project(reply, &caller).is_err());
    Ok(())
}

#[test]
fn rejects_queue_receipts_that_carry_turn_fields() -> Result<()> {
    let caller = PeerId::parse("a".repeat(64))?;
    let until = 1_700_000_000_000;

    let mut queued_reserved = queued(peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED, Some(until));
    queued_reserved.reserved_turns = Some(1);
    assert!(project(queued_reserved, &caller).is_err());

    let mut queued_limit = queued(peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED, Some(until));
    queued_limit.turn_limit = Some(3);
    assert!(project(queued_limit, &caller).is_err());

    let mut queued_pair = queued(peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED, Some(until));
    queued_pair.reserved_turns = Some(0);
    queued_pair.turn_limit = Some(3);
    assert!(project(queued_pair, &caller).is_err());

    let mut expired_pair = queued(peer::MessageStatus::MESSAGE_STATUS_EXPIRED, Some(until));
    expired_pair.reserved_turns = Some(1);
    expired_pair.turn_limit = Some(3);
    assert!(project(expired_pair, &caller).is_err());
    Ok(())
}

#[test]
fn rejects_batches_foreign_senders_and_ambiguous_shapes() -> Result<()> {
    let caller = PeerId::parse("a".repeat(64))?;
    let id = message_id();
    let mut batch = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id.clone()));
    batch.request_batch = peer::PeerBatch {
        batch_id: Some("batch".into()),
        ..Default::default()
    }
    .into();
    assert!(project(batch, &caller).is_err());

    assert!(
        project(
            accepted(
                peer::MessageStatus::MESSAGE_STATUS_ACCEPTED,
                &PeerId::parse("b".repeat(64))?,
                Some(id.clone())
            ),
            &caller
        )
        .is_err()
    );
    assert!(
        project(
            accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, None),
            &caller
        )
        .is_err()
    );
    assert!(
        project(
            accepted(
                peer::MessageStatus::MESSAGE_STATUS_UNSPECIFIED,
                &caller,
                Some(id.clone())
            ),
            &caller
        )
        .is_err()
    );
    assert!(project(peer::StatusResponse::default(), &caller).is_err());
    assert!(project(queued(peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED, Some(0)), &caller).is_err());
    assert!(
        project(
            queued(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, Some(1_700_000_000_000)),
            &caller
        )
        .is_err()
    );

    let both = peer::StatusResponse {
        message: peer::MessageMetadata {
            message_id: Some(id),
            sender_peer_id: Some(caller.to_string()),
            ..Default::default()
        }
        .into(),
        status: Some(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED.into()),
        queued_until_ms: Some(1_700_000_000_000),
        ..Default::default()
    };
    assert!(project(both, &caller).is_err());

    let unknown = peer::StatusResponse {
        message: peer::MessageMetadata {
            message_id: Some(message_id()),
            sender_peer_id: Some(caller.to_string()),
            ..Default::default()
        }
        .into(),
        status: Some(buffa::EnumValue::from(999)),
        queued_until_ms: None,
        ..Default::default()
    };
    assert!(project(unknown, &caller).is_err());
    Ok(())
}

#[test]
fn rejects_unknown_unspecified_or_misplaced_work_status() -> Result<()> {
    let caller = PeerId::parse("a".repeat(64))?;
    let id = message_id();

    let mut unspecified = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id.clone()));
    unspecified.work_status = Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_UNSPECIFIED.into());
    assert!(project(unspecified, &caller).is_err());

    let mut unknown = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id.clone()));
    unknown.work_status = Some(buffa::EnumValue::from(999));
    assert!(project(unknown, &caller).is_err());

    let mut queued_with_work = queued(peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED, Some(1_700_000_000_000));
    queued_with_work.work_status = Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_OFFERED.into());
    assert!(project(queued_with_work, &caller).is_err());

    let mut expired_with_work = queued(peer::MessageStatus::MESSAGE_STATUS_EXPIRED, Some(1_700_000_000_000));
    expired_with_work.work_status = Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_CLAIMED.into());
    assert!(project(expired_with_work, &caller).is_err());

    let mut reply = accepted(peer::MessageStatus::MESSAGE_STATUS_ACCEPTED, &caller, Some(id));
    reply.message.get_or_insert_default().reply_to_message_id = Some(message_id());
    reply.work_status = Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_COMPLETED.into());
    assert!(project(reply.clone(), &caller).is_err());
    reply.message.get_or_insert_default().reply_to_message_id = None;
    reply.request_batch = peer::PeerBatch {
        batch_id: Some("batch".into()),
        ..Default::default()
    }
    .into();
    assert!(project(reply, &caller).is_err());
    Ok(())
}
