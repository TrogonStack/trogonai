use super::{Caller, ConnectorDeliveryError, Location, Store, owner};
use anyhow::{Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::{
    board::{ConnectorKey, PrincipalId},
    thread::ConnectorTarget,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
#[derive(Deserialize)]
struct InverseClaim {
    board: String,
    owner: PrincipalId,
    key: ConnectorKey,
    external_thread: String,
    external_message: Option<String>,
    root: String,
    message: Option<String>,
}

#[derive(Clone, Copy)]
enum InverseKind {
    Location,
    GroupMessage,
}
impl InverseKind {
    fn event_kind(self) -> &'static str {
        match self {
            Self::Location => "connector.location_claimed",
            Self::GroupMessage => "connector.group_message_linked",
        }
    }
}

fn claim_subject(
    board: &str,
    owner: &PrincipalId,
    key: &ConnectorKey,
    thread: &ConnectorTarget,
    message: Option<&str>,
) -> Result<String> {
    crate::board_id(board)?;
    let hash = Sha256::digest(serde_json::to_vec(&(owner, key, thread.value.as_str(), message))?);
    Ok(format!(
        "trogonai.board.v1.events.{board}.connector_inverse.{}",
        hex::encode(hash)
    ))
}

fn group_subject(
    board: &str,
    owner: &PrincipalId,
    key: &ConnectorKey,
    thread: &ConnectorTarget,
    message: Option<&str>,
) -> Result<String> {
    crate::board_id(board)?;
    let hash = Sha256::digest(serde_json::to_vec(&(
        "group_message",
        owner,
        key,
        thread.value.as_str(),
        message,
    ))?);
    Ok(format!(
        "trogonai.board.v1.events.{board}.connector_inverse.{}",
        hex::encode(hash)
    ))
}

impl Store {
    pub(super) async fn location_with_legacy(
        &self,
        board: &str,
        caller: &Caller,
        location: Location<'_>,
    ) -> Result<Option<(String, String)>> {
        if let Some(found) = self.connector_location(board, &caller.actor(), location).await? {
            return Ok(Some(found));
        }
        let thread: ConnectorTarget = location.thread().to_owned().try_into()?;
        let key: ConnectorKey = thread.key().to_owned().try_into()?;
        let (kind, message) = match location {
            Location::Thread(_) => (InverseKind::Location, None),
            Location::Message(_, message) => (InverseKind::Location, Some(message)),
            Location::GroupMessage(_, message) => (InverseKind::GroupMessage, Some(message)),
            Location::ChannelMessage(_, message) => (InverseKind::Location, Some(message)),
        };
        Ok(self
            .inverse_record(board, caller, &key, &thread, message, kind)
            .await?
            .map(|claim| {
                let message = claim.message.unwrap_or_else(|| claim.root.clone());
                (claim.root, message)
            }))
    }
    async fn inverse_record(
        &self,
        board: &str,
        caller: &Caller,
        key: &ConnectorKey,
        thread: &ConnectorTarget,
        message: Option<&str>,
        kind: InverseKind,
    ) -> Result<Option<InverseClaim>> {
        let owner = owner(caller)?;
        let subject = match kind {
            InverseKind::Location => claim_subject(board, owner, key, thread, message)?,
            InverseKind::GroupMessage => group_subject(board, owner, key, thread, message)?,
        };
        let raw = match self.stream().get_last_raw_message_by_subject(&subject).await {
            Ok(raw) => raw,
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let claim: InverseClaim = serde_json::from_slice(&raw.payload)?;
        let expected_kind = kind.event_kind();
        ensure!(
            raw.headers
                .get("Trogon-Header-actor")
                .is_some_and(|actor| caller.authored_message(actor.as_str()))
                && raw
                    .headers
                    .get("Trogon-Event-Type")
                    .is_some_and(|kind| kind.as_str() == expected_kind)
                && claim.board == board
                && claim.owner == *owner
                && claim.key == *key
                && claim.external_thread == thread.value
                && claim.external_message.as_deref() == message
                && crate::valid_id(&claim.root, "thr-")
                && claim
                    .message
                    .as_ref()
                    .is_none_or(|id| crate::valid_id(id, "thr-") || crate::valid_id(id, "msg-")),
            ConnectorDeliveryError::Unavailable
        );
        Ok(Some(claim))
    }
}

#[cfg(test)]
mod tests;
