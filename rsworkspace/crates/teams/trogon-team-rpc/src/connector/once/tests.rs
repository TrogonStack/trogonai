use super::*;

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
