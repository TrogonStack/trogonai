use anyhow::{Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::{
    board::{ConnectorKey, PrincipalId},
    thread::ConnectorTarget,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_decider_nats::StreamSubjectResolver;

use crate::{
    Family, Store,
    batch::Append,
    caller::{AccessError, Caller},
    connector_authorization::owner,
};

#[derive(Debug, thiserror::Error)]
pub enum ConnectorDeliveryError {
    #[error("external location is already synced with another native location")]
    AlreadySynced,
    #[error("message thread does not sync with this target")]
    NotTarget,
    #[error("invalid connector delivery receipt")]
    Invalid,
    #[error("connector delivery receipt conflicts with an existing receipt")]
    Conflict,
    #[error("connector delivery records are unavailable")]
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct InverseClaim {
    board: String,
    owner: PrincipalId,
    key: ConnectorKey,
    external_thread: ConnectorTarget,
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
    let hash = Sha256::digest(serde_json::to_vec(&(owner, key, thread, message))?);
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
    let hash = Sha256::digest(serde_json::to_vec(&("group_message", owner, key, thread, message))?);
    Ok(format!(
        "trogonai.board.v1.events.{board}.connector_inverse.{}",
        hex::encode(hash)
    ))
}

pub(crate) struct ConnectorLocation<'a> {
    pub key: &'a ConnectorKey,
    pub thread: &'a ConnectorTarget,
    pub external_message: Option<&'a str>,
    pub root: &'a str,
    pub message: Option<&'a str>,
}

impl Store {
    async fn inverse_claim(
        &self,
        board: &str,
        caller: &Caller,
        key: &ConnectorKey,
        thread: &ConnectorTarget,
        message: Option<&str>,
    ) -> Result<Option<InverseClaim>> {
        self.inverse_record(board, caller, key, thread, message, InverseKind::Location)
            .await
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
                && claim.external_thread == *thread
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

    pub(crate) async fn connector_claimed_thread(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
        external_thread: &str,
    ) -> Result<Option<String>> {
        let key: ConnectorKey = key.to_owned().try_into()?;
        let target: ConnectorTarget = external_thread.to_owned().try_into()?;
        ensure!(target.key() == key.as_str(), AccessError::Denied);
        Ok(self
            .inverse_claim(board, caller, &key, &target, None)
            .await?
            .map(|claim| claim.root))
    }

    pub(crate) async fn connector_claimed_message(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
        external_thread: &str,
        external_message: &str,
    ) -> Result<Option<(String, String)>> {
        let key: ConnectorKey = key.to_owned().try_into()?;
        let target: ConnectorTarget = external_thread.to_owned().try_into()?;
        ensure!(target.key() == key.as_str(), AccessError::Denied);
        let claim = match self
            .inverse_record(
                board,
                caller,
                &key,
                &target,
                Some(external_message),
                InverseKind::GroupMessage,
            )
            .await?
        {
            Some(claim) => Some(claim),
            None => {
                self.inverse_claim(board, caller, &key, &target, Some(external_message))
                    .await?
            }
        };
        claim
            .map(|claim| Ok((claim.root, claim.message.ok_or(ConnectorDeliveryError::Unavailable)?)))
            .transpose()
    }

    pub(crate) async fn claim_connector_group_message(
        &self,
        board: &str,
        caller: &Caller,
        location: ConnectorLocation<'_>,
        batch: &mut Vec<Append>,
    ) -> Result<()> {
        let ConnectorLocation {
            key,
            thread,
            external_message,
            root,
            message,
        } = location;
        ensure!(
            external_message.is_some() && message.is_some(),
            ConnectorDeliveryError::Invalid
        );
        if let Some(saved) = self
            .inverse_record(board, caller, key, thread, external_message, InverseKind::GroupMessage)
            .await?
        {
            ensure!(saved.root == root, ConnectorDeliveryError::AlreadySynced);
            if saved.message.as_deref() == message {
                return Ok(());
            }
        }
        let claim = InverseClaim {
            board: board.into(),
            owner: owner(caller)?.clone(),
            key: key.clone(),
            external_thread: thread.clone(),
            external_message: external_message.map(str::to_owned),
            root: root.into(),
            message: message.map(str::to_owned),
        };
        batch.push(Append::new(
            group_subject(board, &claim.owner, key, thread, external_message)?,
            InverseKind::GroupMessage.event_kind(),
            &claim,
        )?);
        Ok(())
    }

    pub(crate) async fn claim_for_delivery(
        &self,
        board: &str,
        caller: &Caller,
        location: ConnectorLocation<'_>,
        batch: &mut Vec<Append>,
    ) -> Result<()> {
        let ConnectorLocation {
            key,
            thread: external,
            external_message,
            root,
            message,
        } = location;
        if let Some(claim) = self
            .inverse_claim(board, caller, key, external, external_message)
            .await?
        {
            ensure!(
                claim.root == root && claim.message.as_deref() == message,
                ConnectorDeliveryError::AlreadySynced
            );
            return Ok(());
        }
        if external_message.is_none() {
            let deterministic = crate::slack_import::root_id(caller, external.as_str())?;
            let adapter = self.aggregate(board, Family::Thread)?;
            match adapter
                .0
                .subject_resolver()
                .resolve_subject_state(&self.stream, &deterministic)
                .await
            {
                Ok(physical) => ensure!(
                    physical.current_position.is_none() || deterministic == root,
                    ConnectorDeliveryError::AlreadySynced
                ),
                Err(crate::ResolveError::Displaced) => return Err(ConnectorDeliveryError::AlreadySynced.into()),
                Err(error) => return Err(error.into()),
            }
            ensure!(
                !self.has_issue_reservation(board, &deterministic).await? || deterministic == root,
                ConnectorDeliveryError::AlreadySynced
            );
        }
        let claim = InverseClaim {
            board: board.into(),
            owner: owner(caller)?.clone(),
            key: key.clone(),
            external_thread: external.clone(),
            external_message: external_message.map(str::to_owned),
            root: root.into(),
            message: message.map(str::to_owned),
        };
        batch.push(Append::new(
            claim_subject(board, &claim.owner, key, external, external_message)?,
            "connector.location_claimed",
            &claim,
        )?);
        Ok(())
    }
}
