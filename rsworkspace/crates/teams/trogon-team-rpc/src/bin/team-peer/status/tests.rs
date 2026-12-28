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
        assert_eq!(document.as_object().map(|row| row.len()), Some(2));
    }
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
