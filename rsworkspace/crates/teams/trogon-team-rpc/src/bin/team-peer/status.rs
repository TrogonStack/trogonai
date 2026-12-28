//! Look up an original sender's assignment receipt without resending private input.
use anyhow::{Result, anyhow, ensure};
use serde::{Serialize, Serializer, ser::SerializeStruct};
use trogon_peer::{IdempotencyKey, MessageId, PeerId};
use trogon_peer_nats::PeerRpcClient;
use trogonai_proto::peers::v1alpha1::{AttachmentRef, MessageStatus, PrivateWorkStatus, StatusRequest, StatusResponse};

#[cfg(test)]
mod tests;

pub(super) fn request_key(key: &str) -> Result<IdempotencyKey> {
    let key = IdempotencyKey::new(key)?;
    ensure!(
        !key.as_str().starts_with("managed-reply-") && !key.as_str().starts_with("cycle-review-"),
        "reserved request ID"
    );
    Ok(key)
}

fn unavailable() -> anyhow::Error {
    anyhow!("status unavailable")
}

fn known_status(response: &StatusResponse) -> Result<MessageStatus> {
    response
        .status
        .as_ref()
        .and_then(|value| value.as_known())
        .filter(|status| *status != MessageStatus::MESSAGE_STATUS_UNSPECIFIED)
        .ok_or_else(unavailable)
}

fn accepted_label(status: MessageStatus) -> Result<&'static str> {
    match status {
        MessageStatus::MESSAGE_STATUS_ACCEPTED => Ok("accepted"),
        MessageStatus::MESSAGE_STATUS_INTAKE_RECORDED => Ok("intake_recorded"),
        MessageStatus::MESSAGE_STATUS_BATCH_PREPARED => Ok("batch_prepared"),
        MessageStatus::MESSAGE_STATUS_APPLICATION_ACKNOWLEDGED => Ok("application_acknowledged"),
        MessageStatus::MESSAGE_STATUS_EXPIRED => Ok("expired"),
        MessageStatus::MESSAGE_STATUS_UNAVAILABLE => Ok("unavailable"),
        MessageStatus::MESSAGE_STATUS_UNRESOLVED => Ok("unresolved"),
        MessageStatus::MESSAGE_STATUS_CANCELLED => Ok("cancelled"),
        MessageStatus::MESSAGE_STATUS_UNSPECIFIED => Err(unavailable()),
    }
}

fn known_work_status(response: &StatusResponse) -> Result<Option<&'static str>> {
    let Some(value) = response.work_status.as_ref() else {
        return Ok(None);
    };
    let status = value.as_known().ok_or_else(unavailable)?;
    match status {
        PrivateWorkStatus::PRIVATE_WORK_STATUS_OFFERED => Ok(Some("offered")),
        PrivateWorkStatus::PRIVATE_WORK_STATUS_CLAIMED => Ok(Some("claimed")),
        PrivateWorkStatus::PRIVATE_WORK_STATUS_LEASE_EXPIRED => Ok(Some("lease_expired")),
        PrivateWorkStatus::PRIVATE_WORK_STATUS_COMPLETED => Ok(Some("completed")),
        PrivateWorkStatus::PRIVATE_WORK_STATUS_CANCELLED => Ok(Some("cancelled")),
        PrivateWorkStatus::PRIVATE_WORK_STATUS_RETRIES_EXHAUSTED => Ok(Some("retries_exhausted")),
        PrivateWorkStatus::PRIVATE_WORK_STATUS_DELIVERY_FAILED => Ok(Some("delivery_failed")),
        PrivateWorkStatus::PRIVATE_WORK_STATUS_UNSPECIFIED => Err(unavailable()),
    }
}

/// Paired automatic ACP turn usage. Both absent on older hosts; incomplete
/// pairs, a zero limit, or reserved above the limit fail closed. Explicit zero
/// reserved is kept.
fn turn_usage(response: &StatusResponse) -> Result<Option<(u32, u32)>> {
    match (response.reserved_turns, response.turn_limit) {
        (None, None) => Ok(None),
        (Some(reserved), Some(limit)) if limit > 0 && reserved <= limit => Ok(Some((reserved, limit))),
        _ => Err(unavailable()),
    }
}

pub(super) enum Receipt {
    Queued(u64),
    QueueExpired(u64),
    Message {
        id: MessageId,
        status: &'static str,
        work_status: Option<&'static str>,
        turns: Option<(u32, u32)>,
    },
}

impl Serialize for Receipt {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Queued(until) | Self::QueueExpired(until) => {
                let mut row = serializer.serialize_struct("Receipt", 2)?;
                let status = if matches!(self, Self::Queued(_)) {
                    "queued"
                } else {
                    "queue_expired"
                };
                row.serialize_field("status", status)?;
                row.serialize_field("queued_until_ms", until)?;
                row.end()
            }
            Self::Message {
                id,
                status,
                work_status,
                turns,
            } => {
                let fields = 2 + usize::from(work_status.is_some()) + if turns.is_some() { 2 } else { 0 };
                let mut row = serializer.serialize_struct("Receipt", fields)?;
                row.serialize_field("status", status)?;
                row.serialize_field("message_id", id.as_str())?;
                if let Some(work_status) = work_status {
                    row.serialize_field("work_status", work_status)?;
                }
                if let Some((reserved, limit)) = turns {
                    row.serialize_field("reserved_turns", reserved)?;
                    row.serialize_field("turn_limit", limit)?;
                }
                row.end()
            }
        }
    }
}

fn receipt(response: StatusResponse, caller: &PeerId) -> Result<Receipt> {
    ensure!(!response.request_batch.is_set(), "status unavailable");
    let status = known_status(&response)?;
    let work_status = known_work_status(&response)?;
    let turns = turn_usage(&response)?;
    match (response.message.as_option(), response.queued_until_ms) {
        (None, Some(until)) if until > 0 => {
            ensure!(work_status.is_none() && turns.is_none(), "status unavailable");
            match status {
                MessageStatus::MESSAGE_STATUS_UNRESOLVED => Ok(Receipt::Queued(until)),
                MessageStatus::MESSAGE_STATUS_EXPIRED => Ok(Receipt::QueueExpired(until)),
                _ => Err(unavailable()),
            }
        }
        (Some(message), None) => {
            ensure!(
                message.sender_peer_id.as_deref() == Some(caller.as_str())
                    && (message.reply_to_message_id.is_none() || (work_status.is_none() && turns.is_none())),
                "status unavailable"
            );
            let id =
                MessageId::new(message.message_id.as_deref().ok_or_else(unavailable)?).map_err(|_| unavailable())?;
            Ok(Receipt::Message {
                id,
                status: accepted_label(status)?,
                work_status,
                turns,
            })
        }
        _ => Err(unavailable()),
    }
}

pub(super) async fn lookup(rpc: &PeerRpcClient, reference: &AttachmentRef, key: &str) -> Result<Receipt> {
    let caller = PeerId::parse(reference.peer_id.as_deref().ok_or_else(unavailable)?)?;
    let response = rpc
        .status(&StatusRequest {
            attachment_ref: reference.clone().into(),
            idempotency_key: Some(key.to_owned()),
        })
        .await
        .map_err(|_| unavailable())?;
    receipt(response, &caller)
}
