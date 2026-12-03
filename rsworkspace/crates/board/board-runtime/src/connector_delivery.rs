use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::{
    board::{ChannelPath, ConnectorKey, Principal, PrincipalId},
    thread::{
        ConnectorCopy, ConnectorDelivery, ConnectorDeliveryAction, ConnectorFiles, ConnectorTarget, ThreadAction,
        ThreadCommand, ThreadError, ThreadState,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_decider_nats::StreamSubjectResolver;

use crate::{
    Family, Store,
    access::{AccessError, Caller},
    batch::Append,
};

pub use board_domain::thread::{ConnectorSyncCause, ConnectorTargetKind};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectorFilesInput {
    Unspecified,
    Refused,
    Sent(Vec<String>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectorCopyInput {
    pub thread: String,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectorReceiptInput {
    Thread {
        message: String,
        target: String,
        target_kind: ConnectorTargetKind,
        cause: ConnectorSyncCause,
    },
    Message {
        message: String,
        target: String,
        external: ConnectorCopyInput,
        files: ConnectorFilesInput,
    },
    Files {
        message: String,
        target: String,
        files: ConnectorFilesInput,
    },
    Failed {
        message: String,
        target: String,
        error: String,
    },
}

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectorAttachmentOutcome {
    Attached,
    Existing,
}

#[derive(Debug)]
pub struct ConnectorReceiptOutcome {
    pub attached: Option<ConnectorAttachmentOutcome>,
}

pub struct ConnectorThreadLink {
    pub root: String,
    pub channel: ChannelPath,
    pub targets: Vec<String>,
    pub external: BTreeMap<String, String>,
}

pub struct ConnectorDeliverySnapshot {
    pub link: ConnectorThreadLink,
    pub message: String,
    pub copies: BTreeMap<String, ConnectorCopyRecord>,
    pub undelivered: BTreeMap<String, String>,
}

pub struct ConnectorLocationLookup {
    key: ConnectorKey,
    thread: ConnectorTarget,
    message: Option<String>,
}
impl ConnectorLocationLookup {
    pub fn new(key: String, thread: String, message: Option<String>) -> Result<Self> {
        let key: ConnectorKey = key.try_into()?;
        let thread: ConnectorTarget = thread.try_into()?;
        ensure!(thread.key() == key.as_str(), ConnectorDeliveryError::Invalid);
        if let Some(message) = &message {
            ConnectorCopy::new(thread.clone(), message.clone())?;
        }
        Ok(Self { key, thread, message })
    }
}

pub struct ConnectorLocatedMessage {
    pub key: ConnectorKey,
    pub thread: String,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ConnectorCopyRecord {
    pub thread: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Option<Vec<String>>>,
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

fn owner(caller: &Caller) -> Result<&PrincipalId> {
    let Principal::Workload(owner) = &caller.access.principal else {
        return Err(AccessError::Denied.into());
    };
    ensure!(
        caller.profile.is_none() && caller.access.delegated_cap.is_none(),
        AccessError::Denied
    );
    Ok(owner)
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
        "board.v1.events.{board}.connector_inverse.{}",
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
        "board.v1.events.{board}.connector_inverse.{}",
        hex::encode(hash)
    ))
}

fn files(input: ConnectorFilesInput) -> Result<ConnectorFiles> {
    Ok(match input {
        ConnectorFilesInput::Unspecified => ConnectorFiles::unspecified(),
        ConnectorFilesInput::Refused => ConnectorFiles::refused(),
        ConnectorFilesInput::Sent(ids) => ConnectorFiles::sent(ids)?,
    })
}

fn delivery(caller: &Caller, input: ConnectorReceiptInput) -> Result<(String, ConnectorDelivery)> {
    let (message, target, action) = match input {
        ConnectorReceiptInput::Thread {
            message,
            target,
            target_kind,
            cause,
        } => (message, target, ConnectorDeliveryAction::Thread { target_kind, cause }),
        ConnectorReceiptInput::Message {
            message,
            target,
            external,
            files: sent,
        } => (
            message,
            target,
            ConnectorDeliveryAction::Message {
                external: ConnectorCopy::new(external.thread.try_into()?, external.message)?,
                files: files(sent)?,
            },
        ),
        ConnectorReceiptInput::Files {
            message,
            target,
            files: sent,
        } => (message, target, ConnectorDeliveryAction::Files { files: files(sent)? }),
        ConnectorReceiptInput::Failed { message, target, error } => {
            (message, target, ConnectorDeliveryAction::Failed { error })
        }
    };
    ensure!(
        crate::valid_id(&message, "thr-") || crate::valid_id(&message, "msg-"),
        ConnectorDeliveryError::Invalid
    );
    Ok((
        message,
        ConnectorDelivery::new(owner(caller)?.clone(), target.try_into()?, action)?,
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
    pub async fn connector_retained_delivery(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
    ) -> Result<ConnectorDeliverySnapshot> {
        for _ in 0..16 {
            let head = self.stream().get_info().await?.state.last_sequence;
            let (root, state, channel, keys) = Box::pin(self.retained_delivery_state(board, caller, id)).await?;
            let link = Self::delivery_view(caller, &root, &state, channel, &keys)?;
            let copies = Self::delivery_copies(caller, &state, id, &keys)?;
            let undelivered = state
                .connector_delivery
                .failures(owner(caller)?, id)
                .into_iter()
                .filter(|(target, _)| keys.iter().any(|key| key.as_str() == target.key()))
                .map(|(target, error)| (target.into(), error))
                .collect();
            if self.stream().get_info().await?.state.last_sequence == head {
                return Ok(ConnectorDeliverySnapshot {
                    link,
                    message: id.into(),
                    copies,
                    undelivered,
                });
            }
        }
        Err(ThreadError::RevisionConflict.into())
    }

    pub async fn connector_retained_location(
        &self,
        board: &str,
        caller: &Caller,
        external_thread: &str,
        external_message: Option<&str>,
    ) -> Result<Option<(String, String)>> {
        let target: ConnectorTarget = external_thread.to_owned().try_into()?;
        let location = ConnectorLocationLookup::new(
            target.key().into(),
            external_thread.into(),
            external_message.map(str::to_owned),
        )?;
        Ok(self
            .connector_retained_locations(board, caller, &[location])
            .await?
            .map(|located| (located.thread, located.message)))
    }

    pub async fn connector_retained_locations(
        &self,
        board: &str,
        caller: &Caller,
        locations: &[ConnectorLocationLookup],
    ) -> Result<Option<ConnectorLocatedMessage>> {
        ensure!((1..=4096).contains(&locations.len()), ConnectorDeliveryError::Invalid);
        for _ in 0..16 {
            let head = self.stream().get_info().await?.state.last_sequence;
            let mut found = None;
            for location in locations {
                if let Some((thread, message)) = Box::pin(self.retained_location(
                    board,
                    caller,
                    location.thread.as_str(),
                    location.message.as_deref(),
                ))
                .await?
                {
                    found = Some(ConnectorLocatedMessage {
                        key: location.key.clone(),
                        thread,
                        message,
                    });
                    break;
                }
            }
            if self.stream().get_info().await?.state.last_sequence == head {
                return Ok(found);
            }
        }
        Err(ThreadError::RevisionConflict.into())
    }

    async fn retained_location(
        &self,
        board: &str,
        caller: &Caller,
        external_thread: &str,
        external_message: Option<&str>,
    ) -> Result<Option<(String, String)>> {
        let target: ConnectorTarget = external_thread.to_owned().try_into()?;
        let key = self.authorize_connector_owner(board, caller, target.key()).await?;
        let message_claim = match external_message {
            Some(message) => {
                self.connector_claimed_message(board, caller, key.as_str(), external_thread, message)
                    .await?
            }
            None => None,
        };
        let claimed = match &message_claim {
            Some((root, _)) => Some(root.clone()),
            None => {
                self.connector_claimed_thread(board, caller, key.as_str(), external_thread)
                    .await?
            }
        };
        let root = match &claimed {
            Some(root) => root.clone(),
            None => crate::slack_import::root_id(caller, external_thread)?,
        };
        let state = Box::pin(self.thread_state(board, &root)).await?;
        let Some(primary) = state.root() else {
            ensure!(claimed.is_none(), ConnectorDeliveryError::Unavailable);
            return Ok(None);
        };
        let channel = state.channel.as_deref().context(ThreadError::NoThread)?.parse()?;
        self.authorize_connector(board, caller, &channel, key.as_str()).await?;
        let matching = |message: &board_domain::thread::Message, external_message: Option<&str>| {
            caller.authored_message(&message.author)
                && (message.sync_import.as_ref().is_some_and(|metadata| {
                    metadata.key == key
                        && metadata.origin.as_ref().is_some_and(|origin| {
                            (origin.thread() == external_thread || origin.subthread() == Some(external_thread))
                                && external_message.is_none_or(|id| origin.message() == id)
                        })
                }) || message.slack_origin.as_ref().is_some_and(|metadata| {
                    metadata.key == key.as_str()
                        && metadata.origin.thread == external_thread
                        && external_message.is_none_or(|id| metadata.origin.message == id)
                }))
        };
        if claimed.is_none() && !matching(primary, None) {
            return Ok(None);
        }
        let message = match external_message {
            None => Some(root.clone()),
            Some(message) => match message_claim {
                Some((claimed_root, message)) => {
                    ensure!(
                        claimed_root == root && state.messages.contains_key(&message),
                        ConnectorDeliveryError::Unavailable
                    );
                    Some(message)
                }
                None => state
                    .messages
                    .values()
                    .find(|candidate| matching(candidate, Some(message)))
                    .map(|message| message.id.clone()),
            },
        };
        Ok(message
            .filter(|message| state.messages.contains_key(message))
            .map(|message| (root, message)))
    }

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

    async fn delivery_state(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
    ) -> Result<(String, ThreadState, ChannelPath, Vec<ConnectorKey>)> {
        let found = Box::pin(self.retained_delivery_state(board, caller, id)).await?;
        ensure!(
            found.1.root().is_some_and(|root| !root.is_deleted())
                && found.1.messages.get(id).is_some_and(|message| !message.is_deleted()),
            ThreadError::NoMessage
        );
        Ok(found)
    }

    async fn retained_delivery_state(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
    ) -> Result<(String, ThreadState, ChannelPath, Vec<ConnectorKey>)> {
        owner(caller)?;
        ensure!(
            crate::valid_id(id, "thr-") || crate::valid_id(id, "msg-"),
            ConnectorDeliveryError::Invalid
        );
        let root = self.resolve_thread_id(board, &caller.access, id).await?;
        let state = self.read_thread(board, caller, &root).await?;
        ensure!(
            state.root().is_some() && state.messages.contains_key(id),
            ThreadError::NoMessage
        );
        let channel: ChannelPath = state.channel.as_deref().context(ThreadError::NoThread)?.parse()?;
        let registration = self
            .pull_watchers()
            .await?
            .snapshot(board, &caller.access.principal)
            .await?;
        let registration = registration.registration().ok_or(AccessError::Denied)?;
        let board_state = self.board_state(board).await?;
        let keys = registration
            .sync()
            .iter()
            .filter(|entry| caller.can_sync(&board_state, &channel, &entry.key))
            .map(|entry| ConnectorKey::try_from(entry.key.clone()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(!keys.is_empty(), AccessError::Denied);
        Ok((root, state, channel, keys))
    }

    fn delivery_view(
        caller: &Caller,
        root: &str,
        state: &ThreadState,
        channel: ChannelPath,
        keys: &[ConnectorKey],
    ) -> Result<ConnectorThreadLink> {
        let owner = owner(caller)?;
        let allowed = |target: &ConnectorTarget| keys.iter().any(|key| key.as_str() == target.key());
        let mut targets: std::collections::BTreeSet<String> = state
            .connector_delivery
            .targets(owner)
            .into_keys()
            .filter(allowed)
            .map(String::from)
            .collect();
        let mut external: BTreeMap<String, String> = state
            .connector_delivery
            .external(owner)
            .into_iter()
            .filter(|(target, _)| allowed(target))
            .map(|(target, thread)| (target.into(), thread.into()))
            .collect();
        let primary = state.root().filter(|message| caller.authored_message(&message.author));
        if let Some(metadata) = primary.and_then(|message| message.sync_import.as_ref())
            && keys.iter().any(|key| key == &metadata.key)
            && let Some(origin) = &metadata.origin
        {
            targets.insert(origin.thread().into());
            external.insert(origin.thread().into(), origin.thread().into());
        }
        if let Some(metadata) = primary.and_then(|message| message.slack_origin.as_ref())
            && keys.iter().any(|key| key.as_str() == metadata.key)
        {
            targets.insert(metadata.origin.thread.clone());
            external.insert(metadata.origin.thread.clone(), metadata.origin.thread.clone());
        }
        Ok(ConnectorThreadLink {
            root: root.into(),
            channel,
            targets: targets.into_iter().collect(),
            external,
        })
    }

    pub async fn connector_thread_link(&self, board: &str, caller: &Caller, id: &str) -> Result<ConnectorThreadLink> {
        let (root, state, channel, keys) = self.delivery_state(board, caller, id).await?;
        Self::delivery_view(caller, &root, &state, channel, &keys)
    }

    fn delivery_copies(
        caller: &Caller,
        state: &ThreadState,
        id: &str,
        keys: &[ConnectorKey],
    ) -> Result<BTreeMap<String, ConnectorCopyRecord>> {
        let owner = owner(caller)?;
        let mut copies = BTreeMap::new();
        let selected = state.messages.get(id).ok_or(ThreadError::NoMessage)?;
        if caller.authored_message(&selected.author) {
            if let Some(metadata) = &selected.sync_import
                && keys.iter().any(|key| key == &metadata.key)
                && let Some(origin) = &metadata.origin
            {
                let target: ConnectorTarget = origin.thread().to_owned().try_into()?;
                copies.insert(
                    origin.thread().into(),
                    ConnectorCopyRecord {
                        thread: origin.subthread().unwrap_or(origin.thread()).into(),
                        message: origin.message().into(),
                        files: state
                            .connector_delivery
                            .files(owner, id, &target)
                            .and_then(ConnectorFiles::as_wire),
                    },
                );
            }
            if let Some(metadata) = &selected.slack_origin
                && keys.iter().any(|key| key.as_str() == metadata.key)
            {
                copies.insert(
                    metadata.origin.thread.clone(),
                    ConnectorCopyRecord {
                        thread: metadata.origin.thread.clone(),
                        message: metadata.origin.message.clone(),
                        files: None,
                    },
                );
            }
        }
        for (target, (copy, files)) in state.connector_delivery.copies(owner, id) {
            if keys.iter().any(|key| key.as_str() == target.key()) {
                copies.insert(
                    target.into(),
                    ConnectorCopyRecord {
                        thread: copy.thread().as_str().into(),
                        message: copy.message().into(),
                        files: files.as_wire(),
                    },
                );
            }
        }
        Ok(copies)
    }

    pub async fn connector_copies(
        &self,
        board: &str,
        caller: &Caller,
        ids: &[String],
    ) -> Result<BTreeMap<String, BTreeMap<String, ConnectorCopyRecord>>> {
        owner(caller)?;
        ensure!((1..=100).contains(&ids.len()), ConnectorDeliveryError::Invalid);
        let mut result = BTreeMap::new();
        for id in ids {
            match self.delivery_state(board, caller, id).await {
                Ok((_, state, _, keys)) => {
                    result.insert(id.clone(), Self::delivery_copies(caller, &state, id, &keys)?);
                }
                Err(error)
                    if error.chain().any(|cause| {
                        matches!(
                            cause.downcast_ref::<ThreadError>(),
                            Some(ThreadError::NoMessage | ThreadError::NoThread)
                        ) || matches!(cause.downcast_ref::<AccessError>(), Some(AccessError::Denied))
                    }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(result)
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

    pub async fn record_connector_receipt(
        &self,
        board: &str,
        caller: &Caller,
        input: ConnectorReceiptInput,
    ) -> Result<ConnectorReceiptOutcome> {
        let (id, delivery) = delivery(caller, input)?;
        for _ in 0..16 {
            let head = self.stream.get_info().await?.state.last_sequence;
            let (root, state, channel, keys) = self.delivery_state(board, caller, &id).await?;
            let key = self
                .authorize_connector(board, caller, &channel, delivery.key())
                .await?;
            let view = Self::delivery_view(caller, &root, &state, channel, &keys)?;
            let is_target = view.targets.iter().any(|target| target == delivery.target().as_str());
            let attached = match delivery.action() {
                ConnectorDeliveryAction::Thread { .. } if is_target => {
                    return Ok(ConnectorReceiptOutcome {
                        attached: Some(ConnectorAttachmentOutcome::Existing),
                    });
                }
                ConnectorDeliveryAction::Thread { .. } => Some(ConnectorAttachmentOutcome::Attached),
                _ => {
                    ensure!(is_target, ConnectorDeliveryError::NotTarget);
                    None
                }
            };
            if let ConnectorDeliveryAction::Message { external, .. } = delivery.action()
                && let Some(primary) =
                    Self::delivery_copies(caller, &state, &id, &keys)?.get(delivery.target().as_str())
            {
                ensure!(
                    primary.thread == external.thread().as_str() && primary.message == external.message(),
                    ConnectorDeliveryError::AlreadySynced
                );
            }
            let command = ThreadCommand {
                thread_id: root.clone(),
                actor: caller.actor(),
                actor_profile: caller.actor_profile(),
                actor_is_workload: true,
                can_write_locked: true,
                idempotency_key: None,
                action: ThreadAction::RecordConnectorDelivery {
                    message: id.clone(),
                    delivery: delivery.clone(),
                },
            };
            let events = match state.decide(&command) {
                Ok(events) => events,
                Err(ThreadError::NoChange) => return Ok(ConnectorReceiptOutcome { attached }),
                Err(error) => return Err(error.into()),
            };
            let physical = self
                .aggregate(board, Family::Thread)?
                .0
                .subject_resolver()
                .resolve_subject_state(&self.stream, &root)
                .await?;
            let mut batch = Vec::new();
            match delivery.action() {
                ConnectorDeliveryAction::Thread {
                    target_kind: ConnectorTargetKind::Thread,
                    ..
                } => {
                    self.claim_for_delivery(
                        board,
                        caller,
                        ConnectorLocation {
                            key: &key,
                            thread: delivery.target(),
                            external_message: None,
                            root: &root,
                            message: None,
                        },
                        &mut batch,
                    )
                    .await?
                }
                ConnectorDeliveryAction::Message { external, .. } => {
                    self.claim_for_delivery(
                        board,
                        caller,
                        ConnectorLocation {
                            key: &key,
                            thread: external.thread(),
                            external_message: None,
                            root: &root,
                            message: None,
                        },
                        &mut batch,
                    )
                    .await?;
                    self.claim_for_delivery(
                        board,
                        caller,
                        ConnectorLocation {
                            key: &key,
                            thread: external.thread(),
                            external_message: Some(external.message()),
                            root: &root,
                            message: Some(&id),
                        },
                        &mut batch,
                    )
                    .await?;
                }
                _ => {}
            }
            for event in events {
                batch.push(Append::new(
                    physical.subject.as_str().into(),
                    event.change.kind(),
                    &event,
                )?);
            }
            self.authorize_connector(board, caller, &view.channel, delivery.key())
                .await?;
            if self.append_batch_at(head, &caller.actor(), &batch).await? {
                return Ok(ConnectorReceiptOutcome { attached });
            }
        }
        Err(ThreadError::RevisionConflict.into())
    }
}
