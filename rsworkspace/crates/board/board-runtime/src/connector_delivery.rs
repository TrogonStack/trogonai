use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use board_domain::{
    board::{ChannelPath, ConnectorKey},
    thread::{
        ConnectorCopy, ConnectorDelivery, ConnectorFiles, ConnectorTarget, ThreadAction, ThreadCommand, ThreadError,
        ThreadState,
    },
};
use serde::Serialize;
use trogon_decider::{EventEncode, EventType};
use trogon_decider_nats::StreamSubjectResolver;
use trogonai_proto::board::threads::{
    ConnectorDeliveryActionCase,
    v1::{self},
};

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
            copy(thread.clone(), message.clone())?;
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
    let files = match input {
        ConnectorFilesInput::Unspecified => ConnectorFiles {
            status: v1::connector_files::Status::Unspecified.into(),
            ids: Vec::new(),
        },
        ConnectorFilesInput::Refused => ConnectorFiles {
            status: v1::connector_files::Status::Refused.into(),
            ids: Vec::new(),
        },
        ConnectorFilesInput::Sent(ids) => {
            ensure!(
                ids.len() <= 10
                    && ids
                        .iter()
                        .all(|id| { (1..=300).contains(&id.encode_utf16().count()) && !id.contains('\0') }),
                ConnectorDeliveryError::Invalid
            );
            ConnectorFiles {
                status: v1::connector_files::Status::Sent.into(),
                ids,
            }
        }
    };
    Ok(files)
}

fn copy(thread: ConnectorTarget, message: String) -> Result<ConnectorCopy> {
    ensure!(
        (1..=300).contains(&message.encode_utf16().count()) && !message.contains('\0'),
        ConnectorDeliveryError::Invalid
    );
    Ok(ConnectorCopy {
        thread: thread.into(),
        message,
    })
}

fn delivery_from(
    owner: board_domain::board::PrincipalId,
    target: ConnectorTarget,
    action: ConnectorDeliveryActionCase,
) -> Result<ConnectorDelivery> {
    let target_key = target.key().to_owned();
    let invalid = match &action {
        ConnectorDeliveryActionCase::Message(delivered) => delivered
            .external
            .as_option()
            .is_none_or(|external| external.thread().key() != target_key),
        ConnectorDeliveryActionCase::Files(delivered) => {
            delivered.files.as_option().is_none_or(ConnectorFiles::is_unspecified)
        }
        ConnectorDeliveryActionCase::Failed(failed) => {
            !(1..=500).contains(&failed.error.encode_utf16().count()) || failed.error.contains('\0')
        }
        ConnectorDeliveryActionCase::Thread(_) => false,
    };
    ensure!(!invalid, ConnectorDeliveryError::Invalid);
    Ok(ConnectorDelivery {
        owner: trogonai_proto::board::v1::PrincipalId {
            value: owner.as_str().to_owned(),
        }
        .into(),
        target: target.into(),
        action: Some(action),
    })
}

fn delivery(caller: &Caller, input: ConnectorReceiptInput) -> Result<(String, ConnectorDelivery)> {
    let (message, target, action) = match input {
        ConnectorReceiptInput::Thread {
            message,
            target,
            target_kind,
            cause,
        } => (
            message,
            target,
            ConnectorDeliveryActionCase::Thread(Box::new(v1::ConnectorThreadDelivery {
                target_kind: target_kind.into(),
                cause: cause.into(),
            })),
        ),
        ConnectorReceiptInput::Message {
            message,
            target,
            external,
            files: sent,
        } => (
            message,
            target,
            ConnectorDeliveryActionCase::Message(Box::new(v1::ConnectorMessageDelivery {
                external: copy(external.thread.try_into()?, external.message)?.into(),
                files: files(sent)?.into(),
            })),
        ),
        ConnectorReceiptInput::Files {
            message,
            target,
            files: sent,
        } => (
            message,
            target,
            ConnectorDeliveryActionCase::Files(Box::new(v1::ConnectorFilesDelivery {
                files: files(sent)?.into(),
            })),
        ),
        ConnectorReceiptInput::Failed { message, target, error } => (
            message,
            target,
            ConnectorDeliveryActionCase::Failed(Box::new(v1::ConnectorFailedDelivery { error })),
        ),
    };
    ensure!(
        crate::valid_id(&message, "thr-") || crate::valid_id(&message, "msg-"),
        ConnectorDeliveryError::Invalid
    );
    Ok((
        message,
        delivery_from(owner(caller)?.clone(), target.try_into()?, action)?,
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
            let delivery_owner = trogonai_proto::board::v1::PrincipalId {
                value: owner(caller)?.as_str().to_owned(),
            };
            let undelivered = state
                .connector_delivery()
                .failures(&delivery_owner, id)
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
                && (message.sync_import.as_option().is_some_and(|metadata| {
                    metadata
                        .key
                        .as_option()
                        .is_some_and(|stored| stored.value == key.as_str())
                        && metadata.origin.as_option().is_some_and(|origin| {
                            (origin.thread() == external_thread || origin.subthread() == Some(external_thread))
                                && external_message.is_none_or(|id| origin.message() == id)
                        })
                }) || message.slack_origin.as_option().is_some_and(|metadata| {
                    metadata.key == key.as_str()
                        && metadata.origin.as_option().is_some_and(|origin| {
                            origin.thread == external_thread && external_message.is_none_or(|id| origin.message == id)
                        })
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
                        claimed_root == root && state.message(&message).is_some(),
                        ConnectorDeliveryError::Unavailable
                    );
                    Some(message)
                }
                None => state
                    .messages()
                    .find(|candidate| matching(candidate, Some(message)))
                    .map(|message| message.id.clone()),
            },
        };
        Ok(message
            .filter(|message| state.message(message).is_some())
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
                && found.1.message(id).is_some_and(|message| !message.is_deleted()),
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
            state.root().is_some() && state.message(id).is_some(),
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
        let owner = trogonai_proto::board::v1::PrincipalId {
            value: owner(caller)?.as_str().to_owned(),
        };
        let allowed = |target: &ConnectorTarget| keys.iter().any(|key| key.as_str() == target.key());
        let mut targets: std::collections::BTreeSet<String> = state
            .connector_delivery()
            .targets(&owner)
            .into_keys()
            .filter(allowed)
            .map(String::from)
            .collect();
        let mut external: BTreeMap<String, String> = state
            .connector_delivery()
            .external(&owner)
            .into_iter()
            .filter(|(target, _)| allowed(target))
            .map(|(target, thread)| (target.into(), thread.into()))
            .collect();
        let primary = state.root().filter(|message| caller.authored_message(&message.author));
        if let Some(metadata) = primary.and_then(|message| message.sync_import.as_option())
            && keys.iter().any(|key| {
                metadata
                    .key
                    .as_option()
                    .is_some_and(|stored| stored.value == key.as_str())
            })
            && let Some(origin) = metadata.origin.as_option()
        {
            targets.insert(origin.thread().into());
            external.insert(origin.thread().into(), origin.thread().into());
        }
        if let Some(metadata) = primary.and_then(|message| message.slack_origin.as_option())
            && keys.iter().any(|key| key.as_str() == metadata.key)
            && let Some(origin) = metadata.origin.as_option()
        {
            targets.insert(origin.thread.clone());
            external.insert(origin.thread.clone(), origin.thread.clone());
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
        let owner = trogonai_proto::board::v1::PrincipalId {
            value: owner(caller)?.as_str().to_owned(),
        };
        let mut copies = BTreeMap::new();
        let selected = state.message(id).ok_or(ThreadError::NoMessage)?;
        if caller.authored_message(&selected.author) {
            if let Some(metadata) = selected.sync_import.as_option()
                && keys.iter().any(|key| {
                    metadata
                        .key
                        .as_option()
                        .is_some_and(|stored| stored.value == key.as_str())
                })
                && let Some(origin) = metadata.origin.as_option()
            {
                let target: ConnectorTarget = origin.thread().to_owned().try_into()?;
                copies.insert(
                    origin.thread().into(),
                    ConnectorCopyRecord {
                        thread: origin.subthread().unwrap_or(origin.thread()).into(),
                        message: origin.message().into(),
                        files: state
                            .connector_delivery()
                            .files(&owner, id, &target)
                            .and_then(ConnectorFiles::as_wire),
                    },
                );
            }
            if let Some(metadata) = selected.slack_origin.as_option()
                && keys.iter().any(|key| key.as_str() == metadata.key)
                && let Some(origin) = metadata.origin.as_option()
            {
                copies.insert(
                    origin.thread.clone(),
                    ConnectorCopyRecord {
                        thread: origin.thread.clone(),
                        message: origin.message.clone(),
                        files: None,
                    },
                );
            }
        }
        for (target, (copy, files)) in state.connector_delivery().copies(&owner, id) {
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
                Some(ConnectorDeliveryActionCase::Thread(_)) if is_target => {
                    return Ok(ConnectorReceiptOutcome {
                        attached: Some(ConnectorAttachmentOutcome::Existing),
                    });
                }
                Some(ConnectorDeliveryActionCase::Thread(_)) => Some(ConnectorAttachmentOutcome::Attached),
                _ => {
                    ensure!(is_target, ConnectorDeliveryError::NotTarget);
                    None
                }
            };
            if let Some(ConnectorDeliveryActionCase::Message(delivered)) = delivery.action()
                && let Some(external) = delivered.external.as_option()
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
                Some(ConnectorDeliveryActionCase::Thread(thread))
                    if thread.target_kind.as_known() == Some(ConnectorTargetKind::Thread) =>
                {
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
                Some(ConnectorDeliveryActionCase::Message(delivered)) => {
                    let Some(external) = delivered.external.as_option() else {
                        continue;
                    };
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
                batch.push(Append::encoded(
                    physical.subject.as_str().into(),
                    event.event_type()?,
                    event.encode()?,
                ));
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
