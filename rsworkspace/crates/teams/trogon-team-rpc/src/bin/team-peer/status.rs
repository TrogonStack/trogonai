//! Look up an original sender's assignment receipt without resending private input.
use anyhow::{Result, anyhow, ensure};
use serde::{Serialize, Serializer, ser::SerializeStruct};
use trogon_peer::{IdempotencyKey, MessageId, PeerId};
use trogon_peer_nats::PeerRpcClient;
use trogonai_proto::peers::v1alpha1::{AttachmentRef, MessageStatus, StatusRequest, StatusResponse};

#[cfg(test)]
mod tests;

pub(super) fn request_key(key: &str) -> Result<IdempotencyKey> {
    let key = IdempotencyKey::new(key)?;
    ensure!(!key.as_str().starts_with("managed-reply-"), "reserved request ID");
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

pub(super) enum Receipt {
    Queued(u64),
    QueueExpired(u64),
    Message { id: MessageId, status: &'static str },
}

impl Serialize for Receipt {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut row = serializer.serialize_struct("Receipt", 2)?;
        match self {
            Self::Queued(until) | Self::QueueExpired(until) => {
                let status = if matches!(self, Self::Queued(_)) {
                    "queued"
                } else {
                    "queue_expired"
                };
                row.serialize_field("status", status)?;
                row.serialize_field("queued_until_ms", until)?;
            }
            Self::Message { id, status } => {
                row.serialize_field("status", status)?;
                row.serialize_field("message_id", id.as_str())?;
            }
        }
        row.end()
    }
}

fn receipt(response: StatusResponse, caller: &PeerId) -> Result<Receipt> {
    ensure!(!response.request_batch.is_set(), "status unavailable");
    let status = known_status(&response)?;
    match (response.message.as_option(), response.queued_until_ms) {
        (None, Some(until)) if until > 0 => match status {
            MessageStatus::MESSAGE_STATUS_UNRESOLVED => Ok(Receipt::Queued(until)),
            MessageStatus::MESSAGE_STATUS_EXPIRED => Ok(Receipt::QueueExpired(until)),
            _ => Err(unavailable()),
        },
        (Some(message), None) => {
            ensure!(
                message.sender_peer_id.as_deref() == Some(caller.as_str()),
                "status unavailable"
            );
            let id =
                MessageId::new(message.message_id.as_deref().ok_or_else(unavailable)?).map_err(|_| unavailable())?;
            Ok(Receipt::Message {
                id,
                status: accepted_label(status)?,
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
