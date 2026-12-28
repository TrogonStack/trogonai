use super::*;
use trogonai_proto::peers::v1alpha1 as peer;

const SENDER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WORKER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const REVIEWER: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const MESSAGE: &str = "mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm";
const REPLY: &str = "rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr";

fn attachment() -> peer::AttachmentRef {
    peer::AttachmentRef {
        peer_id: Some(SENDER.into()),
        ..Default::default()
    }
}

fn step(review: bool) -> Step<'static> {
    Step {
        key: "checkout-1",
        expected_id: Some(MESSAGE),
        implementer: WORKER,
        review,
    }
}

fn status(
    recipient: &str,
    sender: &str,
    message_id: &str,
    work: Option<peer::PrivateWorkStatus>,
    reply_id: Option<&str>,
    acknowledged: Option<bool>,
) -> peer::StatusResponse {
    peer::StatusResponse {
        message: peer::MessageMetadata {
            message_id: Some(message_id.into()),
            sender_peer_id: Some(sender.into()),
            recipient_peer_id: Some(recipient.into()),
            ..Default::default()
        }
        .into(),
        status: Some(peer::MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED.into()),
        work_status: work.map(Into::into),
        managed_reply_id: reply_id.map(str::to_owned),
        managed_reply_acknowledged: acknowledged,
        ..Default::default()
    }
}

fn ready(recipient: &str, work: Option<peer::PrivateWorkStatus>) -> peer::StatusResponse {
    status(recipient, SENDER, MESSAGE, work, Some(REPLY), Some(true))
}

fn assert_reply(reply: &Reply, acknowledged: bool) {
    assert_eq!(reply.id, REPLY);
    assert_eq!(reply.request, MESSAGE);
    assert_eq!(reply.acknowledged, acknowledged);
}

#[test]
fn direct_progress_returns_managed_reply_when_fields_are_set() -> anyhow::Result<()> {
    let reply = step(false)
        .progress(&attachment(), &ready(WORKER, None))?
        .ok_or_else(|| anyhow::anyhow!("expected managed reply"))?;
    assert_reply(&reply, true);

    let pending = step(false).progress(
        &attachment(),
        &status(WORKER, SENDER, MESSAGE, None, Some(REPLY), Some(false)),
    )?;
    assert_reply(
        &pending.ok_or_else(|| anyhow::anyhow!("expected unacknowledged reply"))?,
        false,
    );
    Ok(())
}

#[test]
fn review_progress_requires_completed_work_and_distinct_recipient() -> anyhow::Result<()> {
    let reply = step(true)
        .progress(
            &attachment(),
            &ready(REVIEWER, Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_COMPLETED)),
        )?
        .ok_or_else(|| anyhow::anyhow!("expected managed reply"))?;
    assert_reply(&reply, true);
    Ok(())
}

#[test]
fn earlier_work_or_missing_managed_reply_waits() -> anyhow::Result<()> {
    let direct = step(false);
    for work in [
        peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_OFFERED,
        peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_CLAIMED,
        peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_LEASE_EXPIRED,
    ] {
        assert!(
            step(true)
                .progress(&attachment(), &ready(REVIEWER, Some(work)))?
                .is_none()
        );
    }
    assert!(
        direct
            .progress(&attachment(), &status(WORKER, SENDER, MESSAGE, None, None, None))?
            .is_none()
    );
    assert!(
        direct
            .progress(&attachment(), &status(WORKER, SENDER, MESSAGE, None, Some(REPLY), None),)
            .is_err()
    );
    assert!(
        direct
            .progress(&attachment(), &status(WORKER, SENDER, MESSAGE, None, None, Some(true)),)
            .is_err()
    );
    Ok(())
}

#[test]
fn rejects_failed_work_self_review_swapped_sender_and_mismatched_ids() -> anyhow::Result<()> {
    let direct = step(false);
    for work in [
        peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_CANCELLED,
        peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_DELIVERY_FAILED,
        peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_RETRIES_EXHAUSTED,
    ] {
        assert!(
            step(true)
                .progress(&attachment(), &ready(REVIEWER, Some(work)))
                .is_err()
        );
    }

    let mut self_review = step(true);
    self_review.implementer = REVIEWER;
    assert!(
        self_review
            .progress(
                &attachment(),
                &ready(REVIEWER, Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_COMPLETED)),
            )
            .is_err()
    );

    assert!(
        direct
            .progress(
                &attachment(),
                &status(SENDER, WORKER, MESSAGE, None, Some(REPLY), Some(true)),
            )
            .is_err()
    );

    let other = "n".repeat(64);
    assert!(
        direct
            .progress(
                &attachment(),
                &status(WORKER, SENDER, other.as_str(), None, Some(REPLY), Some(true)),
            )
            .is_err()
    );

    let mut queued = ready(WORKER, None);
    queued.queued_until_ms = Some(1);
    assert!(direct.progress(&attachment(), &queued).is_err());

    let mut reply_shape = ready(WORKER, None);
    reply_shape.message.get_or_insert_default().reply_to_message_id = Some(MESSAGE.into());
    assert!(direct.progress(&attachment(), &reply_shape).is_err());
    Ok(())
}

fn reply() -> Reply {
    Reply {
        id: REPLY.into(),
        request: MESSAGE.into(),
        presentation: None,
        acknowledged: false,
    }
}

fn request() -> peer::MessageMetadata {
    peer::MessageMetadata {
        message_id: Some(MESSAGE.into()),
        sender_peer_id: Some(SENDER.into()),
        recipient_peer_id: Some(WORKER.into()),
        ..Default::default()
    }
}

fn prepared(reply_to: Option<&str>, message_id: &str) -> peer::PreparedMessage {
    peer::PreparedMessage {
        metadata: peer::MessageMetadata {
            message_id: Some(message_id.into()),
            reply_to_message_id: reply_to.map(str::to_owned),
            sender_peer_id: Some(WORKER.into()),
            recipient_peer_id: Some(SENDER.into()),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

#[test]
fn prepare_rejects_wrong_parent_unrelated_message_and_mixed_batch() {
    for messages in [
        vec![prepared(Some("other-parent"), REPLY)],
        vec![prepared(Some(MESSAGE), "unrelated")],
        vec![prepared(Some(MESSAGE), REPLY), prepared(Some(MESSAGE), "extra")],
    ] {
        let response = peer::PrepareBatchResponse {
            batch: peer::PeerBatch {
                batch_id: Some("one".into()),
                message_ids: vec![REPLY.into()],
                ..Default::default()
            }
            .into(),
            messages,
            ..Default::default()
        };
        assert!(reply().prepare(&request(), response).is_err());
    }
}

#[test]
fn cancelled_work_ends_the_wait_even_when_the_reviewer_never_acknowledged() {
    let mut response = ready(REVIEWER, Some(Work::PRIVATE_WORK_STATUS_CANCELLED));
    response.status = Some(Delivery::MESSAGE_STATUS_BATCH_PREPARED.into());
    assert!(step(true).progress(&attachment(), &response).is_err());
}
