use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use board_domain::{
    board::{ChannelPath, ConnectorKey},
    thread::{
        ConnectorCopy, ConnectorDelivery, ConnectorDeliveryAction, ConnectorFiles, ConnectorTarget, ThreadAction,
        ThreadCommand, ThreadError, ThreadState,
    },
};
use serde::Serialize;
use trogon_decider_nats::StreamSubjectResolver;

use crate::{
    Family, Store,
    access::{AccessError, Caller},
    batch::Append,
    connector_authorization::owner,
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

pub use crate::connector_claims::ConnectorDeliveryError;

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

pub(crate) use crate::connector_claims::ConnectorLocation;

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
