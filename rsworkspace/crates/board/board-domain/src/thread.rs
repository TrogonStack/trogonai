use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;

use crate::board::ChannelPath;
pub use crate::constants::VERCEL_POST_KEY_PREFIX;
pub use crate::task::{
    Task, TaskCommand, TaskError, TaskEvent, TaskExt, TaskStatus, VercelTaskCommand, VercelTaskStart, WorkCompletion,
    WorkDisposition,
};
use crate::task::{TaskEventCase, TaskStatusCase};
pub use crate::thread_error::ThreadError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_decider::{Active, Decider, Decision, Events, Evolve, Terminal, TerminalCheck, WritePrecondition};
pub use trogonai_board_threads_proto::threads::ThreadEventPayloadError as EventDecodeError;
use trogonai_board_threads_proto::threads::v1;
use trogonai_board_threads_proto::threads::v1::__buffa::oneof::attachment::Source;
pub use trogonai_board_threads_proto::threads::v1::{
    ActorProfile, Attachment, Block, ConnectorActor, ConnectorActorKind, ConnectorCopy, ConnectorDelivery,
    ConnectorDeliveryState, ConnectorFiles, ConnectorImportMetadata, ConnectorKey, ConnectorLink, ConnectorOrigin,
    ConnectorSyncCause, ConnectorTarget, ConnectorTargetKind, Content, Conversation, ConversationAction, Labels,
    Message, Receipt, SlackImportMetadata, SlackImportOrigin, StringSet, ThreadChange, ThreadEvent,
};
pub use trogonai_board_threads_proto::threads::{
    ConnectorDeliveryActionCase, ConversationActionCase, ThreadChangeCase, state_v1,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::ClaimCheck;
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FetchFailureReason;

mod redacted_event;
pub use redacted_event::RedactedThreadEvent;

/// A Files claim check carried by a Board command. The generated protobuf
/// type has no `Eq`, which Thread actions require.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentClaimCheck(pub ClaimCheck);

impl PartialEq for AttachmentClaimCheck {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for AttachmentClaimCheck {}

pub trait MessageFieldExt<T> {
    fn as_ref(&self) -> Option<&T>;
    fn is_some(&self) -> bool;
    fn is_none(&self) -> bool;
    fn or_else<F>(self, fallback: F) -> Option<T>
    where
        F: FnOnce() -> Option<T>;
    fn map<U, F>(self, map: F) -> Option<U>
    where
        F: FnOnce(T) -> U;
}

impl<T: Default, P: buffa::ProtoBox<T>> MessageFieldExt<T> for buffa::MessageField<T, P> {
    fn as_ref(&self) -> Option<&T> {
        self.as_option()
    }

    fn is_some(&self) -> bool {
        self.is_set()
    }

    fn is_none(&self) -> bool {
        self.is_unset()
    }

    fn or_else<F>(self, fallback: F) -> Option<T>
    where
        F: FnOnce() -> Option<T>,
    {
        self.into_option().or_else(fallback)
    }

    fn map<U, F>(self, map: F) -> Option<U>
    where
        F: FnOnce(T) -> U,
    {
        self.into_option().map(map)
    }
}

static EMPTY_LABELS: Labels = Labels { entries: Vec::new() };

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelCondition {
    Any,
    Absent,
    Equal(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelChange {
    pub key: String,
    pub condition: LabelCondition,
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ThreadAction {
    Collaborate(ConversationAction),
    React {
        message: String,
        emoji: crate::emoji::Emoji,
        remove: bool,
    },
    Post {
        channel: String,
        content: Content,
        #[serde(default)]
        labels: Labels,
    },
    PostWithSync {
        channel: String,
        content: Content,
        labels: Labels,
        no_sync: bool,
    },
    ImportSlackRoot {
        channel: String,
        content: Content,
        key: String,
        origin: SlackImportOrigin,
        no_sync: bool,
    },
    ImportSlackReply {
        id: String,
        content: Content,
        key: String,
        origin: SlackImportOrigin,
        no_sync: bool,
    },
    ImportConnectorRoot {
        channel: String,
        content: Content,
        labels: Labels,
        metadata: ConnectorImportMetadata,
        no_sync: bool,
    },
    ImportConnectorReply {
        id: String,
        content: Content,
        labels: Labels,
        metadata: ConnectorImportMetadata,
        no_sync: bool,
        after: Option<String>,
        reply_to: Option<String>,
    },
    ImportConnectorChange {
        channel: ChannelPath,
        action: Box<ThreadAction>,
        from: Option<ConnectorKey>,
        author: ConnectorActor,
        mentioned: BTreeMap<String, ConnectorActor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_context: Option<String>,
    },
    ConnectorLinks {
        id: String,
        links: Vec<ConnectorLink>,
    },
    RecordConnectorDelivery {
        message: String,
        delivery: ConnectorDelivery,
    },
    Reply {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        no_sync: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
        after: Option<String>,
        content: Content,
        #[serde(default)]
        labels: Labels,
    },
    Edit {
        id: String,
        if_revision: Option<u64>,
        content: Content,
    },
    EditTaskRoot {
        id: String,
        if_revision: u64,
        content: Content,
    },
    Delete {
        id: String,
        if_revision: Option<u64>,
    },
    Labels {
        id: String,
        changes: Vec<LabelChange>,
    },
    VercelLabels {
        id: String,
        changes: BTreeMap<String, Option<String>>,
        expected: BTreeMap<String, Option<String>>,
    },
    CreateTask {
        channel: String,
        content: Content,
        #[serde(default)]
        labels: Labels,
        #[serde(default)]
        needs: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignee: Option<String>,
    },
    AttachTask,
    StartVercelTask {
        root: Option<VercelTaskRoot>,
        start: VercelTaskStart,
    },
    HandoffTask {
        assignee: String,
    },
    #[serde(skip)]
    CloseGraphEffect {
        proposal: String,
    },
    #[serde(skip)]
    CloseClaimAttempt {
        request: String,
        attempt: u64,
        if_revision: u64,
    },
    ClaimReady {
        if_revision: u64,
        lease_ms: u64,
        now_ms: u64,
    },
    Task {
        command: TaskCommand,
        now_ms: u64,
    },
    VercelTask {
        command: VercelTaskCommand,
        now_ms: u64,
    },
    LinkAttachmentFile {
        message: String,
        attachment: String,
        file_import_id: String,
        attempt: u32,
        claim_check: AttachmentClaimCheck,
    },
    MarkAttachmentUnavailable {
        message: String,
        attachment: String,
        file_import_id: String,
        attempt: u32,
        reason: FetchFailureReason,
        retryable: bool,
    },
    RetryAttachment {
        message: String,
        attachment: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VercelTaskRoot {
    pub channel: String,
    pub content: Content,
    pub labels: Labels,
    pub no_sync: bool,
}

impl ThreadAction {
    pub fn fingerprint(&self) -> Result<[u8; 32], ThreadError> {
        let mut canonical;
        let action = if matches!(
            self,
            Self::Reply {
                no_sync: Some(false),
                ..
            }
        ) {
            canonical = self.clone();
            if let Self::Reply { no_sync, .. } = &mut canonical {
                *no_sync = None;
            }
            &canonical
        } else {
            self
        };
        // Execution time is assigned by the service and differs across client retries.
        let bytes = match action {
            ThreadAction::Task {
                command: TaskCommand::SetNeeds { needs, .. },
                ..
            } => serde_json::to_vec(&("task.set_needs", needs)),
            ThreadAction::Task { command, .. } => serde_json::to_vec(&("task", command)),
            ThreadAction::ClaimReady {
                if_revision, lease_ms, ..
            } => serde_json::to_vec(&("claim_ready", if_revision, lease_ms)),
            ThreadAction::CloseClaimAttempt {
                request,
                attempt,
                if_revision,
            } => serde_json::to_vec(&("close_claim_attempt", request, attempt, if_revision)),
            ThreadAction::CloseGraphEffect { proposal } => serde_json::to_vec(&("close_graph_effect", proposal)),
            action => serde_json::to_vec(action),
        }
        .map_err(|_| ThreadError::Invalid("command serialization"))?;
        Ok(Sha256::digest(bytes).into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadCommand {
    #[serde(default)]
    pub can_write_locked: bool,
    #[serde(default)]
    pub actor_is_workload: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_profile: Option<ActorProfile>,
    pub thread_id: String,
    pub actor: String,
    pub idempotency_key: Option<String>,
    pub action: ThreadAction,
}

/// How Board answered a process-manager settle for one attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentSettleOutcome {
    Applied,
    AlreadyHeld,
    IgnoredStale,
    IgnoredGone,
}

/// The floor and message revision a user retry established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryAttachmentOutcome {
    pub floor: u32,
    pub revision: u64,
}

impl ThreadCommand {
    pub fn is_vercel_post(&self) -> bool {
        self.idempotency_key
            .as_deref()
            .is_some_and(|key| key.starts_with(crate::constants::VERCEL_POST_KEY_PREFIX))
    }

    pub fn fingerprint(&self) -> Result<[u8; 32], ThreadError> {
        if let ThreadAction::ImportConnectorRoot { channel, metadata, .. } = &self.action {
            let bytes = serde_json::to_vec(&("connector.post", &self.actor, channel, &metadata.key))
                .map_err(|_| ThreadError::Invalid("command serialization"))?;
            return Ok(Sha256::digest(bytes).into());
        }
        if let ThreadAction::ImportConnectorReply { metadata, reply_to, .. } = &self.action {
            let bytes = serde_json::to_vec(&("connector.reply", &self.actor, &self.thread_id, &metadata.key, reply_to))
                .map_err(|_| ThreadError::Invalid("command serialization"))?;
            return Ok(Sha256::digest(bytes).into());
        }
        if matches!(self.action, ThreadAction::ImportSlackReply { .. }) {
            let bytes = serde_json::to_vec(&(&self.actor, &self.action))
                .map_err(|_| ThreadError::Invalid("command serialization"))?;
            return Ok(Sha256::digest(bytes).into());
        }
        if !self.is_vercel_post() {
            return self.action.fingerprint();
        }
        // A compatibility post ID identifies its writer and destination, even when a retry
        // carries different text or arrives after the thread has moved past its reply anchor.
        let bytes = match &self.action {
            ThreadAction::Post { channel, .. } | ThreadAction::PostWithSync { channel, .. } => {
                serde_json::to_vec(&("post", &self.actor, channel))
            }
            ThreadAction::Reply { reply_to, .. } => {
                serde_json::to_vec(&("reply", &self.actor, &self.thread_id, reply_to))
            }
            ThreadAction::StartVercelTask {
                root: Some(root),
                start,
            } => {
                return ThreadAction::CreateTask {
                    channel: root.channel.clone(),
                    content: root.content.clone(),
                    labels: root.labels.clone(),
                    needs: start.needs.clone(),
                    assignee: start.assignee.clone(),
                }
                .fingerprint();
            }
            _ => return self.action.fingerprint(),
        }
        .map_err(|_| ThreadError::Invalid("command serialization"))?;
        Ok(Sha256::digest(bytes).into())
    }
}

pub trait MessageExt {
    fn mentioned_profiles(&self) -> Vec<(&String, &ConnectorActor)>;
    fn connector_links(&self) -> &[ConnectorLink];
    fn is_deleted(&self) -> bool;
    fn replace_content(&mut self, content: &Content);
    fn advance_revision(&mut self) -> Result<(), ThreadError>;
}

impl MessageExt for Message {
    fn mentioned_profiles(&self) -> Vec<(&String, &ConnectorActor)> {
        let mut actors: Vec<_> = self
            .mentioned_actors
            .as_option()
            .map_or(&[][..], |mentioned| &mentioned.entries)
            .iter()
            .filter_map(|entry| entry.actor.as_option().map(|actor| (&entry.handle, actor)))
            .collect();
        if let Some(metadata) = self.sync_import.as_option()
            && let Some(mentioned) = metadata.mentioned.as_option()
        {
            actors.extend(mentioned.iter().filter(|(actor, _)| {
                !self
                    .mentioned_actors
                    .as_option()
                    .is_some_and(|saved| saved.contains_key(actor))
            }));
        }
        actors
    }

    fn connector_links(&self) -> &[ConnectorLink] {
        if self.links.is_empty() {
            self.sync_import.as_option().map_or(&[], |metadata| &metadata.links)
        } else {
            &self.links
        }
    }

    fn is_deleted(&self) -> bool {
        !self.content.is_set()
    }

    fn replace_content(&mut self, content: &Content) {
        self.mentions = string_set(mentioned_handles(&content.markdown)).into();
        let mut replacement = content.clone();
        if let Some(current) = self.content.as_option_mut() {
            replacement.attachments = std::mem::take(&mut current.attachments);
        }
        self.content = replacement.into();
    }

    fn advance_revision(&mut self) -> Result<(), ThreadError> {
        self.revision = self.revision.checked_add(1).ok_or(ThreadError::RevisionOverflow)?;
        Ok(())
    }
}

pub fn mentioned_handles(markdown: &str) -> BTreeSet<String> {
    markdown
        .match_indices('@')
        .filter_map(|(at, _)| {
            let previous = markdown[..at].chars().next_back();
            if previous.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '@' | '\\')) {
                return None;
            }
            let rest = &markdown[at + 1..];
            if let Some(bracketed) = rest.strip_prefix('[') {
                let (id, _) = bracketed.split_once(']')?;
                return (!id.is_empty() && !id.chars().any(char::is_whitespace)).then(|| id.to_owned());
            }
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
                .unwrap_or(rest.len());
            let handle = &rest[..end];
            handle
                .starts_with(|c: char| c.is_ascii_alphanumeric())
                .then(|| handle.to_owned())
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct ThreadState(state_v1::ThreadStateSnapshot);

impl Deref for ThreadState {
    type Target = state_v1::ThreadStateSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn check_receipt(receipt: &Receipt, message: &Message) -> Result<(), ThreadError> {
    if receipt.key.trim().is_empty()
        || receipt.fingerprint.len() != 32
        || receipt.message_id != message.id
        || receipt.revision == 0
        || receipt.revision > message.revision
    {
        return Err(ThreadError::Invalid("message receipt"));
    }
    Ok(())
}

impl TryFrom<state_v1::ThreadStateSnapshot> for ThreadState {
    type Error = ThreadError;

    fn try_from(value: state_v1::ThreadStateSnapshot) -> Result<Self, Self::Error> {
        if value.thread_id.as_ref() != value.message_order.first()
            || value.thread_id.is_some() != value.channel.is_some()
        {
            return Err(ThreadError::Invalid("thread root"));
        }
        if let Some(channel) = &value.channel {
            channel
                .parse::<ChannelPath>()
                .map_err(|_| ThreadError::Invalid("channel path"))?;
        }

        let mut messages = BTreeMap::new();
        for entry in &value.messages {
            let message = entry.message.as_option().ok_or(ThreadError::Invalid("message entry"))?;
            if entry.id.is_empty()
                || entry.id != message.id
                || message.revision == 0
                || messages.insert(&entry.id, message).is_some()
            {
                return Err(ThreadError::Invalid("message entry"));
            }
        }
        let mut actors = BTreeSet::new();
        for actor in &value.receipts {
            if !actors.insert(&actor.actor) {
                return Err(ThreadError::Invalid("receipt actor"));
            }
            let mut keys = BTreeSet::new();
            for entry in &actor.entries {
                let receipt = entry
                    .receipt
                    .as_option()
                    .ok_or(ThreadError::Invalid("message receipt"))?;
                if entry.key != receipt.key || !keys.insert(&entry.key) {
                    return Err(ThreadError::Invalid("receipt key"));
                }
                let message = messages
                    .get(&receipt.message_id)
                    .ok_or(ThreadError::Invalid("receipt message"))?;
                check_receipt(receipt, message)?;
            }
        }
        if value.message_order.len() != messages.len()
            || value.message_order.iter().any(|id| messages.remove(id).is_none())
        {
            return Err(ThreadError::Invalid("message order"));
        }
        let state = Self(value);
        if state.task().is_some() && state.root().is_none_or(MessageExt::is_deleted) {
            return Err(ThreadError::Invalid("task root"));
        }
        let mut fences = BTreeSet::new();
        if let Some(held) = &state.transfer_fence {
            if state.task().is_some() {
                return Err(ThreadError::Invalid("transfer fence acquisition"));
            }
            fences.insert(held);
        }
        if state.closed_transfer_fences.iter().any(|id| !fences.insert(id))
            || state.declined_transfer_fences.iter().any(|declined| {
                declined.reason == v1::transfer_fence_declined::Reason::Unspecified
                    || !fences.insert(&declined.transfer_id)
            })
        {
            return Err(ThreadError::Invalid("transfer fence history"));
        }
        Ok(state)
    }
}

impl From<ThreadState> for state_v1::ThreadStateSnapshot {
    fn from(value: ThreadState) -> Self {
        value.0
    }
}

impl AsRef<state_v1::ThreadStateSnapshot> for ThreadState {
    fn as_ref(&self) -> &state_v1::ThreadStateSnapshot {
        &self.0
    }
}

fn labels_from_map(labels: BTreeMap<String, String>) -> Labels {
    Labels {
        entries: labels
            .into_iter()
            .map(|(key, value)| v1::Label { key, value })
            .collect(),
    }
}

fn labels_to_map(labels: &Labels) -> BTreeMap<String, String> {
    labels
        .entries
        .iter()
        .map(|entry| (entry.key.clone(), entry.value.clone()))
        .collect()
}

fn string_set(values: BTreeSet<String>) -> StringSet {
    StringSet {
        values: values.into_iter().collect(),
    }
}

fn labels(message: &Message) -> &Labels {
    message.labels.as_option().unwrap_or(&EMPTY_LABELS)
}

fn labels_mut(message: &mut Message) -> &mut Labels {
    if !message.labels.is_set() {
        message.labels = Labels::new().into();
    }
    unwrap_initialized(message.labels.as_option_mut())
}

fn unwrap_initialized<T>(value: Option<T>) -> T {
    match value {
        Some(value) => value,
        None => unreachable!("value initialized"),
    }
}

fn mentions_mut(message: &mut Message) -> &mut StringSet {
    if !message.mentions.is_set() {
        message.mentions = StringSet::new().into();
    }
    unwrap_initialized(message.mentions.as_option_mut())
}

fn sync_import_mut(message: &mut Message) -> Option<&mut ConnectorImportMetadata> {
    message.sync_import.as_option_mut()
}

pub trait ConnectorActorExt {
    fn handle(&self) -> &str;
    fn profile(&self) -> &ActorProfile;
    fn kind(&self) -> ConnectorActorKind;
}

impl ConnectorActorExt for ConnectorActor {
    fn handle(&self) -> &str {
        &self.handle
    }

    fn profile(&self) -> &ActorProfile {
        self.profile.as_option().unwrap_or(&DEFAULT_PROFILE)
    }

    fn kind(&self) -> ConnectorActorKind {
        self.kind.as_known().unwrap_or_default()
    }
}

static DEFAULT_PROFILE: ActorProfile = ActorProfile {
    name: String::new(),
    avatar: None,
    workflow_repository: None,
    workflow_repository_id: None,
};

pub trait ConnectorOriginExt {
    fn channel(&self) -> Option<&str>;
    fn thread(&self) -> &str;
    fn subthread(&self) -> Option<&str>;
    fn message(&self) -> &str;
}

impl ConnectorOriginExt for ConnectorOrigin {
    fn channel(&self) -> Option<&str> {
        self.channel.as_deref()
    }

    fn thread(&self) -> &str {
        &self.thread
    }

    fn subthread(&self) -> Option<&str> {
        self.subthread.as_deref()
    }

    fn message(&self) -> &str {
        &self.message
    }
}

pub trait ConnectorTargetExt {
    fn as_str(&self) -> &str;
    fn key(&self) -> &str;
}

impl ConnectorTargetExt for ConnectorTarget {
    fn as_str(&self) -> &str {
        &self.value
    }

    fn key(&self) -> &str {
        self.value.split_once(':').map_or("", |(key, _)| key)
    }
}

pub trait ConnectorCopyExt {
    fn thread(&self) -> &ConnectorTarget;
    fn message(&self) -> &str;
}

impl ConnectorCopyExt for ConnectorCopy {
    fn thread(&self) -> &ConnectorTarget {
        self.thread.as_option().unwrap_or(&DEFAULT_TARGET)
    }

    fn message(&self) -> &str {
        &self.message
    }
}

static DEFAULT_TARGET: ConnectorTarget = ConnectorTarget { value: String::new() };

pub trait ConnectorFilesExt {
    fn is_unspecified(&self) -> bool;
    fn as_wire(&self) -> Option<Option<Vec<String>>>;
}

impl ConnectorFilesExt for ConnectorFiles {
    fn is_unspecified(&self) -> bool {
        self.status.as_known() == Some(v1::connector_files::Status::Unspecified)
    }

    fn as_wire(&self) -> Option<Option<Vec<String>>> {
        match self.status.as_known() {
            Some(v1::connector_files::Status::Unspecified) | None => None,
            Some(v1::connector_files::Status::Refused) => Some(None),
            Some(v1::connector_files::Status::Sent) => Some(Some(self.ids.clone())),
        }
    }
}

pub trait ConnectorDeliveryExt {
    fn owner(&self) -> &trogonai_board_proto::v1::PrincipalId;
    fn target(&self) -> &ConnectorTarget;
    fn action(&self) -> Option<&ConnectorDeliveryActionCase>;
    fn key(&self) -> &str;
}

impl ConnectorDeliveryExt for ConnectorDelivery {
    fn owner(&self) -> &trogonai_board_proto::v1::PrincipalId {
        self.owner.as_option().unwrap_or(&DEFAULT_PRINCIPAL)
    }

    fn target(&self) -> &ConnectorTarget {
        self.target.as_option().unwrap_or(&DEFAULT_TARGET)
    }

    fn action(&self) -> Option<&ConnectorDeliveryActionCase> {
        self.action.as_ref()
    }

    fn key(&self) -> &str {
        self.target().key()
    }
}

static DEFAULT_PRINCIPAL: trogonai_board_proto::v1::PrincipalId =
    trogonai_board_proto::v1::PrincipalId { value: String::new() };

pub trait ConnectorDeliveryStateExt {
    fn is_empty(&self) -> bool;
    fn targets(&self, owner: &trogonai_board_proto::v1::PrincipalId) -> BTreeMap<String, ConnectorTargetKind>;
    fn external(&self, owner: &trogonai_board_proto::v1::PrincipalId) -> BTreeMap<String, ConnectorTarget>;
    fn copies(
        &self,
        owner: &trogonai_board_proto::v1::PrincipalId,
        message: &str,
    ) -> BTreeMap<String, (ConnectorCopy, ConnectorFiles)>;
    fn files(
        &self,
        owner: &trogonai_board_proto::v1::PrincipalId,
        message: &str,
        target: &ConnectorTarget,
    ) -> Option<&ConnectorFiles>;
    fn failures(&self, owner: &trogonai_board_proto::v1::PrincipalId, message: &str) -> BTreeMap<String, String>;
    /// Returns the first recorded copy of `message` at `target`, whichever workload delivered it.
    fn delivered_copy(&self, message: &str, target: &str) -> Option<&ConnectorCopy>;
    fn apply(&mut self, message: &str, delivery: &ConnectorDelivery) -> Result<bool, ThreadError>;
}

impl ConnectorDeliveryStateExt for ConnectorDeliveryState {
    fn is_empty(&self) -> bool {
        self.owners.is_empty()
    }

    fn targets(&self, owner: &trogonai_board_proto::v1::PrincipalId) -> BTreeMap<String, ConnectorTargetKind> {
        self.owners
            .iter()
            .find(|saved| saved.owner.as_option() == Some(owner))
            .map(|state| {
                state
                    .targets
                    .iter()
                    .filter_map(|entry| {
                        Some((
                            entry.target.as_option()?.value.clone(),
                            entry.state.as_option()?.kind.as_known().unwrap_or_default(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn external(&self, owner: &trogonai_board_proto::v1::PrincipalId) -> BTreeMap<String, ConnectorTarget> {
        let Some(state) = self.owners.iter().find(|saved| saved.owner.as_option() == Some(owner)) else {
            return BTreeMap::new();
        };
        let mut targets: BTreeMap<_, _> = state
            .targets
            .iter()
            .filter(|entry| {
                entry
                    .state
                    .as_option()
                    .is_some_and(|state| state.kind.as_known() == Some(ConnectorTargetKind::Thread))
            })
            .filter_map(|entry| {
                let target = entry.target.as_option()?.clone();
                Some((target.value.clone(), target))
            })
            .collect();
        targets.extend(state.external.iter().filter_map(|entry| {
            Some((
                entry.target.as_option()?.value.clone(),
                entry.external.as_option()?.clone(),
            ))
        }));
        targets
    }

    fn copies(
        &self,
        owner: &trogonai_board_proto::v1::PrincipalId,
        message: &str,
    ) -> BTreeMap<String, (ConnectorCopy, ConnectorFiles)> {
        self.owners
            .iter()
            .find(|saved| saved.owner.as_option() == Some(owner))
            .and_then(|state| state.messages.iter().find(|saved| saved.message_id == message))
            .map(|state| {
                state
                    .copies
                    .iter()
                    .filter_map(|entry| {
                        let copy = entry.state.as_option()?.external.as_option()?.clone();
                        let files = entry.state.as_option()?.files.as_option()?.clone();
                        Some((entry.target.as_option()?.value.clone(), (copy, files)))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn files(
        &self,
        owner: &trogonai_board_proto::v1::PrincipalId,
        message: &str,
        target: &ConnectorTarget,
    ) -> Option<&ConnectorFiles> {
        self.owners
            .iter()
            .find(|saved| saved.owner.as_option() == Some(owner))?
            .messages
            .iter()
            .find(|saved| saved.message_id == message)?
            .copies
            .iter()
            .find(|entry| entry.target.as_option() == Some(target))?
            .state
            .as_option()?
            .files
            .as_option()
    }

    fn failures(&self, owner: &trogonai_board_proto::v1::PrincipalId, message: &str) -> BTreeMap<String, String> {
        self.owners
            .iter()
            .find(|saved| saved.owner.as_option() == Some(owner))
            .and_then(|state| state.messages.iter().find(|saved| saved.message_id == message))
            .map(|state| {
                state
                    .copies
                    .iter()
                    .filter_map(|entry| {
                        Some((
                            entry.target.as_option()?.value.clone(),
                            entry.state.as_option()?.error.clone()?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn delivered_copy(&self, message: &str, target: &str) -> Option<&ConnectorCopy> {
        self.owners
            .iter()
            .flat_map(|state| state.messages.iter().filter(|saved| saved.message_id == message))
            .flat_map(|state| state.copies.iter())
            .filter(|entry| entry.target.as_option().is_some_and(|saved| saved.value == target))
            .find_map(|entry| entry.state.as_option()?.external.as_option())
    }

    fn apply(&mut self, message: &str, delivery: &ConnectorDelivery) -> Result<bool, ThreadError> {
        let owner = delivery.owner();
        let state = if let Some(index) = self
            .owners
            .iter()
            .position(|saved| saved.owner.as_option() == Some(owner))
        {
            &mut self.owners[index]
        } else {
            self.owners.push(v1::ConnectorOwnerDeliveryState {
                owner: owner.clone().into(),
                targets: Vec::new(),
                external: Vec::new(),
                messages: Vec::new(),
            });
            unwrap_initialized(self.owners.last_mut())
        };
        let target = delivery.target();
        if let Some(ConnectorDeliveryActionCase::Thread(thread)) = delivery.action() {
            if state
                .targets
                .iter()
                .any(|entry| entry.target.as_option() == Some(target))
            {
                return Ok(false);
            }
            state.targets.push(v1::ConnectorTargetStateEntry {
                target: target.clone().into(),
                state: v1::ConnectorTargetState {
                    kind: thread.target_kind,
                    cause: thread.cause,
                }
                .into(),
            });
            state.targets.sort_by(|left, right| {
                left.target
                    .as_option()
                    .map(|target| target.value.as_str())
                    .cmp(&right.target.as_option().map(|target| target.value.as_str()))
            });
            return Ok(true);
        }
        let message_state = if let Some(index) = state.messages.iter().position(|saved| saved.message_id == message) {
            &mut state.messages[index]
        } else {
            state.messages.push(v1::ConnectorMessageCopies {
                message_id: message.to_owned(),
                copies: Vec::new(),
            });
            unwrap_initialized(state.messages.last_mut())
        };
        let copy = if let Some(index) = message_state
            .copies
            .iter()
            .position(|entry| entry.target.as_option() == Some(target))
        {
            &mut message_state.copies[index]
        } else {
            message_state.copies.push(v1::ConnectorCopyStateEntry {
                target: target.clone().into(),
                state: v1::ConnectorCopyState {
                    message_receipt: Default::default(),
                    file_receipt: Default::default(),
                    failed_receipt: None,
                    external: Default::default(),
                    files: v1::ConnectorFiles {
                        status: v1::connector_files::Status::Unspecified.into(),
                        ids: Vec::new(),
                    }
                    .into(),
                    error: None,
                }
                .into(),
            });
            unwrap_initialized(message_state.copies.last_mut())
        };
        let Some(saved) = copy.state.as_option_mut() else {
            return Err(ThreadError::Invalid("connector delivery"));
        };
        match delivery.action() {
            Some(ConnectorDeliveryActionCase::Message(delivered)) => {
                let Some(external) = delivered.external.as_option() else {
                    return Err(ThreadError::Invalid("connector delivery"));
                };
                let files = delivered.files.as_option().cloned().unwrap_or_default();
                if let Some(receipt) = saved.message_receipt.as_option() {
                    if receipt.external.as_option() != Some(external) {
                        return Err(ThreadError::KeyConflict);
                    }
                    return Ok(false);
                }
                if state
                    .external
                    .iter()
                    .find(|entry| entry.target.as_option() == Some(target))
                    .and_then(|entry| entry.external.as_option())
                    .is_some_and(|saved| saved != external.thread.as_option().unwrap_or(&DEFAULT_TARGET))
                {
                    return Err(ThreadError::KeyConflict);
                }
                if let Some(entry) = state
                    .external
                    .iter_mut()
                    .find(|entry| entry.target.as_option() == Some(target))
                {
                    entry.external = external.thread.clone();
                } else {
                    state.external.push(v1::ConnectorExternalEntry {
                        target: target.clone().into(),
                        external: external.thread.clone(),
                    });
                }
                saved.message_receipt = v1::ConnectorMessageReceipt {
                    external: external.clone().into(),
                    files: files.clone().into(),
                }
                .into();
                saved.external = external.clone().into();
                if !files.is_unspecified() {
                    saved.files = files.into();
                }
                saved.error = None;
            }
            Some(ConnectorDeliveryActionCase::Files(delivered)) => {
                if saved.file_receipt.is_set() {
                    return Ok(false);
                }
                let files = delivered.files.as_option().cloned().unwrap_or_default();
                saved.file_receipt = files.clone().into();
                saved.files = files.into();
            }
            Some(ConnectorDeliveryActionCase::Failed(failed)) => {
                if saved.failed_receipt.is_some() {
                    return Ok(false);
                }
                saved.failed_receipt = Some(failed.error.clone());
                saved.error = Some(failed.error.clone());
            }
            Some(ConnectorDeliveryActionCase::Thread(_)) | None => {
                return Err(ThreadError::Invalid("connector delivery"));
            }
        }
        Ok(true)
    }
}

pub trait ConversationActionExt {
    fn message<'a>(&'a self, root: &'a str) -> &'a str;
    fn needs_management(&self) -> bool;
}

impl ConversationActionExt for ConversationAction {
    fn message<'a>(&'a self, root: &'a str) -> &'a str {
        match self.action.as_ref() {
            Some(ConversationActionCase::Lock(_) | ConversationActionCase::Unlock(_)) | None => root,
            Some(ConversationActionCase::Pin(pin)) => &pin.message,
            Some(ConversationActionCase::Unpin(unpin)) => &unpin.message,
            Some(ConversationActionCase::AddReaction(reaction)) => &reaction.message,
            Some(ConversationActionCase::RemoveReaction(reaction)) => &reaction.message,
        }
    }

    fn needs_management(&self) -> bool {
        matches!(
            self.action.as_ref(),
            Some(
                ConversationActionCase::Lock(_)
                    | ConversationActionCase::Unlock(_)
                    | ConversationActionCase::Pin(_)
                    | ConversationActionCase::Unpin(_)
            )
        )
    }
}

pub trait ConversationExt {
    fn check_reaction(&self, message: &str, content: &str, actor: &str, remove: bool) -> Result<(), ThreadError>;
    fn apply(&mut self, action: &ConversationAction, actor: &str);
    fn forget(&mut self, message: &str);
}

impl ConversationExt for Conversation {
    fn check_reaction(&self, message: &str, content: &str, actor: &str, remove: bool) -> Result<(), ThreadError> {
        let reacted = self
            .reactions
            .iter()
            .find(|saved| saved.message_id == message)
            .and_then(|saved| saved.reactions.iter().find(|entry| entry.content == content))
            .and_then(|entry| entry.actors.as_option())
            .is_some_and(|actors| actors.contains(actor));
        if reacted != remove {
            return Err(ThreadError::NoChange);
        }
        Ok(())
    }

    fn apply(&mut self, action: &ConversationAction, actor: &str) {
        match action.action.as_ref() {
            Some(ConversationActionCase::Lock(lock)) => {
                self.locked = true;
                self.lock_reason.clone_from(&lock.reason);
            }
            Some(ConversationActionCase::Unlock(_)) => {
                self.locked = false;
                self.lock_reason = None;
            }
            Some(ConversationActionCase::Pin(pin)) => self.pinned.push(pin.message.clone()),
            Some(ConversationActionCase::Unpin(unpin)) => self.pinned.retain(|id| id != &unpin.message),
            Some(ConversationActionCase::AddReaction(reaction)) => {
                let message = reaction_message(self, &reaction.message);
                let entry = reaction_entry(message, &reaction.content);
                let actors = reaction_actors(entry);
                actors.insert(actor.into());
            }
            Some(ConversationActionCase::RemoveReaction(reaction)) => {
                if let Some(message) = self
                    .reactions
                    .iter_mut()
                    .find(|saved| saved.message_id == reaction.message)
                    && let Some(index) = message
                        .reactions
                        .iter()
                        .position(|entry| entry.content == reaction.content)
                {
                    let remove_content = {
                        let actors = reaction_actors(&mut message.reactions[index]);
                        actors.remove(actor);
                        actors.is_empty()
                    };
                    if remove_content {
                        message.reactions.remove(index);
                    }
                }
                self.reactions.retain(|message| !message.reactions.is_empty());
            }
            None => {}
        }
    }

    fn forget(&mut self, message: &str) {
        self.pinned.retain(|id| id != message);
        self.reactions.retain(|saved| saved.message_id != message);
    }
}

fn reaction_message<'a>(conversation: &'a mut Conversation, message: &str) -> &'a mut v1::MessageReactions {
    if let Some(index) = conversation
        .reactions
        .iter()
        .position(|saved| saved.message_id == message)
    {
        return &mut conversation.reactions[index];
    }
    conversation.reactions.push(v1::MessageReactions {
        message_id: message.to_owned(),
        reactions: Vec::new(),
    });
    unwrap_initialized(conversation.reactions.last_mut())
}

fn reaction_entry<'a>(message: &'a mut v1::MessageReactions, content: &str) -> &'a mut v1::ReactionEntry {
    if let Some(index) = message.reactions.iter().position(|entry| entry.content == content) {
        return &mut message.reactions[index];
    }
    message.reactions.push(v1::ReactionEntry {
        content: content.to_owned(),
        actors: StringSet::new().into(),
    });
    unwrap_initialized(message.reactions.last_mut())
}

fn reaction_actors(entry: &mut v1::ReactionEntry) -> &mut StringSet {
    if !entry.actors.is_set() {
        entry.actors = StringSet::new().into();
    }
    unwrap_initialized(entry.actors.as_option_mut())
}

impl ThreadState {
    pub fn messages(&self) -> impl Iterator<Item = &Message> {
        self.messages.iter().filter_map(|entry| entry.message.as_option())
    }

    pub fn message(&self, id: &str) -> Option<&Message> {
        self.messages
            .iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| entry.message.as_option())
    }

    /// The live message that holds `attachment`, or the domain refusal a
    /// settle reports as gone.
    fn attachment_message(&self, message: &str, attachment: &str) -> Result<Message, ThreadError> {
        if self.root().is_none_or(MessageExt::is_deleted) {
            return Err(ThreadError::AttachmentGone);
        }
        let message = self
            .message(message)
            .filter(|message| !message.is_deleted())
            .ok_or(ThreadError::AttachmentGone)?;
        if !message
            .content
            .as_option()
            .is_some_and(|content| content.attachments.iter().any(|saved| saved.id == attachment))
        {
            return Err(ThreadError::AttachmentGone);
        }
        Ok(message.clone())
    }

    fn message_index(&self, id: &str) -> Option<usize> {
        self.messages.iter().position(|entry| entry.id == id)
    }

    fn insert_message(&mut self, id: String, message: Message) {
        if let Some(index) = self.message_index(&id) {
            self.0.messages[index].message = message.into();
        } else {
            self.0.messages.push(state_v1::MessageEntry {
                id,
                message: message.into(),
            });
        }
    }

    pub fn receipt(&self, actor: &str, key: &str) -> Option<&Receipt> {
        self.0
            .receipts
            .iter()
            .find(|saved| saved.actor == actor)?
            .entries
            .iter()
            .find(|entry| entry.key == key)?
            .receipt
            .as_option()
    }

    fn insert_receipt(&mut self, actor: String, key: String, receipt: Receipt) {
        let receipts = if let Some(index) = self.0.receipts.iter().position(|saved| saved.actor == actor) {
            &mut self.0.receipts[index]
        } else {
            self.0.receipts.push(state_v1::ActorReceipts {
                actor,
                entries: Vec::new(),
            });
            unwrap_initialized(self.0.receipts.last_mut())
        };
        if let Some(entry) = receipts.entries.iter_mut().find(|entry| entry.key == key) {
            entry.receipt = receipt.into();
        } else {
            receipts.entries.push(state_v1::ReceiptEntry {
                key,
                receipt: receipt.into(),
            });
        }
        receipts.entries.sort_by(|left, right| left.key.cmp(&right.key));
    }

    pub fn connector_delivery(&self) -> &ConnectorDeliveryState {
        self.0.connector_delivery.as_option().unwrap_or(&EMPTY_DELIVERY)
    }

    fn connector_delivery_mut(&mut self) -> &mut ConnectorDeliveryState {
        if !self.0.connector_delivery.is_set() {
            self.0.connector_delivery = ConnectorDeliveryState::default().into();
        }
        unwrap_initialized(self.0.connector_delivery.as_option_mut())
    }

    pub fn conversation(&self) -> &Conversation {
        self.0.conversation.as_option().unwrap_or(&EMPTY_CONVERSATION)
    }

    fn conversation_mut(&mut self) -> &mut Conversation {
        if !self.0.conversation.is_set() {
            self.0.conversation = Conversation::default().into();
        }
        unwrap_initialized(self.0.conversation.as_option_mut())
    }

    pub fn task(&self) -> Option<&Task> {
        self.task.as_option()
    }

    pub fn receipt_message_id(&self, actor: &str, key: &str) -> Option<&str> {
        self.receipt(actor, key).map(|receipt| receipt.message_id.as_str())
    }

    pub fn root(&self) -> Option<&Message> {
        self.thread_id.as_deref().and_then(|id| self.message(id))
    }

    pub fn visible_event(&self, event: &ThreadEvent) -> Result<RedactedThreadEvent, ThreadError> {
        if self.thread_id.as_deref() != Some(event.thread_id.as_str()) {
            return Err(ThreadError::Invalid("event thread"));
        }
        let mut visible = event.clone();
        let event_message = event.message.as_option().ok_or(ThreadError::NoMessage)?;
        let latest = self.message(&event_message.id).ok_or(ThreadError::NoMessage)?;
        if latest.is_deleted() {
            visible.message = latest.clone().into();
            visible.task = Default::default();
            // Task transitions may carry an assignment, dependency, or failure reason.
            if matches!(
                visible.change.as_option().and_then(|change| change.change.as_ref()),
                Some(ThreadChangeCase::Task(_) | ThreadChangeCase::Collaboration(_))
            ) {
                visible.change = deleted_change().into();
            }
        }
        if self.root().is_some_and(MessageExt::is_deleted)
            && let Some(root_labels) = visible.root_labels.as_option_mut()
        {
            root_labels.clear();
        }
        Ok(visible.into())
    }

    fn writable(&self, id: &str, expected: Option<u64>) -> Result<Message, ThreadError> {
        let message = self.message(id).ok_or(ThreadError::NoMessage)?;
        if message.is_deleted() {
            return Err(ThreadError::Deleted);
        }
        if expected.is_some_and(|rev| rev != message.revision) {
            return Err(ThreadError::RevisionConflict);
        }
        let mut next = message.clone();
        next.advance_revision()?;
        Ok(next)
    }

    fn prior_receipt(&self, cmd: &ThreadCommand, fingerprint: [u8; 32]) -> Result<(), ThreadError> {
        let Some(key) = &cmd.idempotency_key else {
            return Ok(());
        };
        if key.trim().is_empty() {
            return Err(ThreadError::Invalid("idempotency key"));
        }
        if let Some(receipt) = self.receipt(&cmd.actor, key) {
            if receipt.fingerprint.as_slice() != fingerprint
                || receipt
                    .actor_is_workload
                    .is_some_and(|kind| kind != cmd.actor_is_workload)
            {
                return Err(ThreadError::KeyConflict);
            }
            return Err(ThreadError::AlreadyApplied {
                message_id: receipt.message_id.clone(),
                revision: receipt.revision,
            });
        }
        Ok(())
    }
}

static EMPTY_DELIVERY: ConnectorDeliveryState = ConnectorDeliveryState { owners: Vec::new() };
static EMPTY_CONVERSATION: Conversation = Conversation {
    locked: false,
    lock_reason: None,
    pinned: Vec::new(),
    reactions: Vec::new(),
};

fn thread_change(change: ThreadChangeCase) -> ThreadChange {
    ThreadChange { change: Some(change) }
}

fn posted_change() -> ThreadChange {
    thread_change(ThreadChangeCase::Posted(Box::default()))
}

fn edited_change() -> ThreadChange {
    thread_change(ThreadChangeCase::Edited(Box::default()))
}

fn linked_change() -> ThreadChange {
    thread_change(ThreadChangeCase::Linked(Box::default()))
}

fn deleted_change() -> ThreadChange {
    thread_change(ThreadChangeCase::Deleted(Box::default()))
}

fn labels_changed_change() -> ThreadChange {
    thread_change(ThreadChangeCase::LabelsChanged(Box::default()))
}

fn task_created_change() -> ThreadChange {
    thread_change(ThreadChangeCase::TaskCreated(Box::default()))
}

fn task_attached_change() -> ThreadChange {
    thread_change(ThreadChangeCase::TaskAttached(Box::default()))
}

fn collaboration_change(action: ConversationAction) -> ThreadChange {
    thread_change(ThreadChangeCase::Collaboration(Box::new(v1::CollaborationChange {
        action: action.into(),
    })))
}

fn connector_delivery_change(delivery: ConnectorDelivery) -> ThreadChange {
    thread_change(ThreadChangeCase::ConnectorDelivery(Box::new(
        v1::ConnectorDeliveryChange {
            delivery: delivery.into(),
        },
    )))
}

fn attachment_linked_change(
    message: String,
    attachment: String,
    file_import_id: String,
    attempt: u32,
    claim_check: ClaimCheck,
) -> ThreadChange {
    thread_change(ThreadChangeCase::AttachmentLinked(Box::new(v1::AttachmentLinked {
        message,
        attachment,
        file_import_id,
        attempt,
        claim_check: claim_check.into(),
    })))
}

fn attachment_unavailable_change(
    message: String,
    attachment: String,
    file_import_id: String,
    attempt: u32,
    reason: FetchFailureReason,
    retryable: bool,
) -> ThreadChange {
    thread_change(ThreadChangeCase::AttachmentUnavailable(Box::new(
        v1::AttachmentUnavailable {
            message,
            attachment,
            file_import_id,
            attempt,
            reason: reason.into(),
            retryable,
        },
    )))
}

fn attachment_retried_change(message: String, attachment: String, floor: u32) -> ThreadChange {
    thread_change(ThreadChangeCase::AttachmentRetried(Box::new(v1::AttachmentRetried {
        message,
        attachment,
        floor,
    })))
}

fn provider_attachment_mut<'a>(message: &'a mut Message, attachment: &str) -> Result<&'a mut Attachment, ThreadError> {
    let saved = message
        .content
        .as_option_mut()
        .and_then(|content| content.attachments.iter_mut().find(|saved| saved.id == attachment))
        .ok_or(ThreadError::AttachmentGone)?;
    if !matches!(saved.source.as_ref(), Some(Source::Provider(_))) {
        return Err(ThreadError::AttachmentGone);
    }
    Ok(saved)
}

fn provider_source_mut(attachment: &mut Attachment) -> Result<&mut v1::ProviderSource, ThreadError> {
    match attachment.source.as_mut() {
        Some(Source::Provider(source)) => Ok(source),
        _ => Err(ThreadError::AttachmentGone),
    }
}

fn task_change(event: TaskEvent) -> ThreadChange {
    thread_change(ThreadChangeCase::Task(Box::new(v1::TaskChange { event: event.into() })))
}

fn new_message(id: &str, actor: &str, content: &Content, labels: &Labels) -> Result<Message, ThreadError> {
    validate_content(content)?;
    for key in labels.keys() {
        validate_label(key)?;
    }
    Ok(Message {
        id: id.into(),
        author: actor.into(),
        no_sync: None,
        slack_origin: Default::default(),
        sync_import: Default::default(),
        mentioned_actors: Default::default(),
        links: Vec::new(),
        reply_to: None,
        revision: 1,
        content: content.clone().into(),
        labels: labels.clone().into(),
        mentions: string_set(mentioned_handles(&content.markdown)).into(),
    })
}

fn validate_label(key: &str) -> Result<(), ThreadError> {
    if key.is_empty() || key.starts_with("board.") || key.chars().any(|c| c.is_whitespace() || c == '=') {
        return Err(ThreadError::Invalid("label key"));
    }
    Ok(())
}

fn validate_content(content: &Content) -> Result<(), ThreadError> {
    for block in &content.blocks {
        let Some((name, version)) = block.schema.rsplit_once('@') else {
            return Err(ThreadError::Invalid("schema reference"));
        };
        if name.is_empty() || !version.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == version) {
            return Err(ThreadError::Invalid("schema reference"));
        }
    }
    Ok(())
}

pub fn validate_connector_source_context(value: &str) -> Result<(), ThreadError> {
    if value.is_empty() || value.encode_utf16().count() > 300 || value.contains('\0') {
        return Err(ThreadError::Invalid("connector source context"));
    }
    Ok(())
}

fn task_status_as_str(task: &Task) -> &'static str {
    match task.status().state.as_ref() {
        Some(TaskStatusCase::Created(_)) => "created",
        Some(TaskStatusCase::Ready(_)) => "ready",
        Some(TaskStatusCase::Claimed(_)) => "claimed",
        Some(TaskStatusCase::Blocked(_)) => "blocked",
        Some(TaskStatusCase::Completed(_)) => "completed",
        Some(TaskStatusCase::Failed(_)) => "failed",
        Some(TaskStatusCase::Canceled(_)) => "canceled",
        None => "",
    }
}

fn task_status_claimed(task: &Task) -> bool {
    matches!(task.status().state.as_ref(), Some(TaskStatusCase::Claimed(_)))
}

fn validate_conversation(
    conversation: &Conversation,
    state: &ThreadState,
    action: &ConversationAction,
    actor: &str,
) -> Result<(), ThreadError> {
    let root = state.thread_id.as_deref().ok_or(ThreadError::NoThread)?;
    let target = action.message(root);
    if state.message(target).is_none_or(MessageExt::is_deleted) {
        return Err(ThreadError::NoMessage);
    }
    match action.action.as_ref() {
        Some(ConversationActionCase::Lock(lock)) => {
            if lock
                .reason
                .as_deref()
                .is_some_and(|v| !matches!(v, "off-topic" | "too heated" | "resolved" | "spam"))
            {
                return Err(ThreadError::Invalid("lock reason"));
            }
            if conversation.locked && conversation.lock_reason == lock.reason {
                return Err(ThreadError::NoChange);
            }
        }
        Some(ConversationActionCase::Unlock(_)) if !conversation.locked => {
            return Err(ThreadError::NoChange);
        }
        Some(ConversationActionCase::Pin(pin)) => {
            if pin.message == root {
                return Err(ThreadError::Invalid("pin a reply comment"));
            }
            if conversation.pinned.contains(&pin.message) {
                return Err(ThreadError::NoChange);
            }
        }
        Some(ConversationActionCase::Unpin(unpin)) if !conversation.pinned.contains(&unpin.message) => {
            return Err(ThreadError::NoChange);
        }
        Some(ConversationActionCase::AddReaction(reaction)) => {
            validate_reaction(conversation, action, &reaction.message, &reaction.content, actor)?;
        }
        Some(ConversationActionCase::RemoveReaction(reaction)) => {
            validate_reaction(conversation, action, &reaction.message, &reaction.content, actor)?;
        }
        _ => {}
    }
    Ok(())
}

fn validate_reaction(
    conversation: &Conversation,
    action: &ConversationAction,
    message: &str,
    content: &str,
    actor: &str,
) -> Result<(), ThreadError> {
    if !matches!(
        content,
        "+1" | "-1" | "laugh" | "hooray" | "confused" | "heart" | "rocket" | "eyes"
    ) {
        return Err(ThreadError::Invalid("reaction"));
    }
    conversation.check_reaction(
        message,
        content,
        actor,
        matches!(action.action.as_ref(), Some(ConversationActionCase::RemoveReaction(_))),
    )
}

impl ThreadState {
    fn new_reply(&self, id: &str, actor: &str, content: &Content, labels: &Labels) -> Result<Message, ThreadError> {
        if id.is_empty() {
            return Err(ThreadError::Invalid("message id"));
        }
        if self.message(id).is_some() {
            return Err(ThreadError::MessageExists);
        }
        new_message(id, actor, content, labels)
    }

    pub fn decide(&self, cmd: &ThreadCommand) -> Result<Vec<ThreadEvent>, ThreadError> {
        self.decide_with_retention(cmd, true)
    }

    fn decide_with_retention(
        &self,
        cmd: &ThreadCommand,
        live_run_details: bool,
    ) -> Result<Vec<ThreadEvent>, ThreadError> {
        if cmd.actor.trim().is_empty() {
            return Err(ThreadError::Invalid("actor"));
        }
        if cmd.thread_id.is_empty() || self.thread_id.as_ref().is_some_and(|id| id != &cmd.thread_id) {
            return Err(ThreadError::Invalid("thread id"));
        }
        if self.task().is_some_and(|task| task.workload_only())
            && !cmd.actor_is_workload
            && match &cmd.action {
                ThreadAction::ClaimReady { .. }
                | ThreadAction::VercelTask {
                    command:
                        VercelTaskCommand::Claim { .. }
                        | VercelTaskCommand::Renew { .. }
                        | VercelTaskCommand::Release { .. }
                        | VercelTaskCommand::Complete { .. }
                        | VercelTaskCommand::Fail { .. }
                        | VercelTaskCommand::Block { proof: Some(_), .. },
                    ..
                } => true,
                ThreadAction::Task { command, .. } => {
                    matches!(command, TaskCommand::Claim { .. }) || command.lease_epoch().is_some()
                }
                _ => false,
            }
        {
            return Err(ThreadError::WorkloadRequired);
        }
        let fingerprint = if cmd.idempotency_key.is_some() {
            cmd.fingerprint()?
        } else {
            [0; 32]
        };
        self.prior_receipt(cmd, fingerprint)?;
        if self.transfer_fence.is_some() {
            return Err(ThreadError::TransferFenced);
        }
        if !cmd.can_write_locked
            && self.conversation().locked
            && !matches!(
                cmd.action,
                ThreadAction::CloseClaimAttempt { .. } | ThreadAction::CloseGraphEffect { .. }
            )
        {
            return Err(ThreadError::Locked);
        }
        if let ThreadAction::ImportConnectorChange {
            channel,
            action,
            from,
            author,
            mentioned,
            source_context,
        } = &cmd.action
        {
            if self.channel.as_deref() != Some(channel.as_str())
                || cmd.idempotency_key.is_some()
                || !matches!(
                    action.as_ref(),
                    ThreadAction::Edit { .. }
                        | ThreadAction::EditTaskRoot { .. }
                        | ThreadAction::Delete { .. }
                        | ThreadAction::React { .. }
                        | ThreadAction::VercelLabels { .. }
                        | ThreadAction::ConnectorLinks { .. }
                )
            {
                return Err(ThreadError::Invalid("connector change"));
            }
            if let Some(source_context) = source_context {
                validate_connector_source_context(source_context)?;
            }
            let mut inner = cmd.clone();
            inner.action = action.as_ref().clone();
            let mut events = self.decide(&inner)?;
            for event in &mut events {
                event.sync_from = from.clone().into();
                event.connector_actor = author.clone().into();
                if let Some(message) = event.message.as_option_mut() {
                    if let Some(source_context) = source_context {
                        let metadata =
                            sync_import_mut(message).ok_or(ThreadError::Invalid("connector source context"))?;
                        let origin = metadata
                            .origin
                            .as_option_mut()
                            .ok_or(ThreadError::Invalid("connector source context"))?;
                        origin.context = Some(source_context.clone());
                    }
                    if let Some(metadata) = sync_import_mut(message) {
                        if let Some(saved) = metadata.mentioned.as_option_mut() {
                            saved.extend(mentioned.clone());
                        }
                    } else if let Some(saved) = message.mentioned_actors.as_option_mut() {
                        saved.extend(mentioned.clone());
                    } else {
                        let mut saved = v1::MentionedActors::default();
                        saved.extend(mentioned.clone());
                        message.mentioned_actors = saved.into();
                    }
                }
            }
            return Ok(events);
        }
        let mut channel = self.channel.as_deref().unwrap_or("");
        let mut snapshots = Vec::new();
        match &cmd.action {
            ThreadAction::CloseGraphEffect { proposal } => {
                if proposal.is_empty()
                    || cmd.idempotency_key.as_deref() != Some(format!("board.graph.close.{proposal}").as_str())
                {
                    return Err(ThreadError::Invalid("graph fence"));
                }
                let root = self.writable(&cmd.thread_id, None)?;
                snapshots.push((
                    thread_change(ThreadChangeCase::GraphEffectClosed(Box::new(v1::GraphEffectClosed {
                        proposal: proposal.clone(),
                    }))),
                    root,
                    None,
                ));
            }

            ThreadAction::CloseClaimAttempt {
                request,
                attempt,
                if_revision,
            } => {
                if cmd.idempotency_key.as_deref() != Some(request.as_str()) || *attempt == 0 {
                    return Err(ThreadError::Invalid("claim fence"));
                }
                let root = self.writable(&cmd.thread_id, Some(*if_revision))?;
                snapshots.push((
                    thread_change(ThreadChangeCase::ClaimAttemptClosed(Box::new(v1::ClaimAttemptClosed {
                        request: request.clone(),
                        attempt: *attempt,
                    }))),
                    root,
                    None,
                ));
            }
            ThreadAction::RecordConnectorDelivery { message, delivery } => {
                if !cmd.actor_is_workload || cmd.actor != delivery.owner().value.replace('%', "%25").replace('+', "%2B")
                {
                    return Err(ThreadError::Invalid("connector receipt owner"));
                }
                let message = self
                    .message(message)
                    .filter(|message| !message.is_deleted())
                    .ok_or(ThreadError::NoMessage)?
                    .clone();
                let mut state = self.connector_delivery().clone();
                if !state.apply(&message.id, delivery)? {
                    return Err(ThreadError::NoChange);
                }
                snapshots.push((connector_delivery_change(delivery.clone()), message, None));
            }
            ThreadAction::LinkAttachmentFile {
                message,
                attachment,
                file_import_id,
                attempt,
                claim_check,
            } => {
                let mut message = self.attachment_message(message, attachment)?;
                let saved = provider_attachment_mut(&mut message, attachment)?;
                if let Some(Source::Provider(source)) = saved.source.as_ref()
                    && source
                        .file_import_id
                        .as_option()
                        .is_some_and(|saved| saved.value != *file_import_id)
                {
                    return Err(ThreadError::AttachmentStale);
                }
                let availability = saved
                    .availability
                    .as_ref()
                    .and_then(|value| value.as_known())
                    .unwrap_or(v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_UNSPECIFIED);
                if availability == v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE {
                    return Err(if *attempt < saved.settled_attempt {
                        ThreadError::AttachmentStale
                    } else {
                        ThreadError::AttachmentAlreadyHeld
                    });
                }
                if *attempt < saved.settled_attempt || (saved.retry_floor > 0 && *attempt <= saved.retry_floor) {
                    return Err(ThreadError::AttachmentStale);
                }
                if availability == v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_UNAVAILABLE
                    && *attempt == saved.settled_attempt
                {
                    return Err(ThreadError::AttachmentAlreadyHeld);
                }
                let source = provider_source_mut(saved)?;
                source.file_import_id = Some(
                    trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId {
                        value: file_import_id.clone(),
                    },
                )
                .into();
                source.claim_check = claim_check.0.clone().into();
                saved.availability = Some(v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE.into());
                saved.settled_attempt = *attempt;
                saved.retry_floor = 0;
                saved.unavailable_reason = FetchFailureReason::FETCH_FAILURE_REASON_UNSPECIFIED.into();
                saved.unavailable_retryable = false;
                message.advance_revision()?;
                snapshots.push((
                    attachment_linked_change(
                        message.id.clone(),
                        attachment.clone(),
                        file_import_id.clone(),
                        *attempt,
                        claim_check.0.clone(),
                    ),
                    message,
                    None,
                ));
            }
            ThreadAction::MarkAttachmentUnavailable {
                message,
                attachment,
                file_import_id,
                attempt,
                reason,
                retryable,
            } => {
                let mut message = self.attachment_message(message, attachment)?;
                let saved = provider_attachment_mut(&mut message, attachment)?;
                if let Some(Source::Provider(source)) = saved.source.as_ref()
                    && source
                        .file_import_id
                        .as_option()
                        .is_some_and(|saved| saved.value != *file_import_id)
                {
                    return Err(ThreadError::AttachmentStale);
                }
                let availability = saved
                    .availability
                    .as_ref()
                    .and_then(|value| value.as_known())
                    .unwrap_or(v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_UNSPECIFIED);
                if availability == v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE {
                    return Err(ThreadError::AttachmentStale);
                }
                if *attempt < saved.settled_attempt || (saved.retry_floor > 0 && *attempt <= saved.retry_floor) {
                    return Err(ThreadError::AttachmentStale);
                }
                if availability == v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_UNAVAILABLE
                    && *attempt == saved.settled_attempt
                {
                    return Err(ThreadError::AttachmentAlreadyHeld);
                }
                let source = provider_source_mut(saved)?;
                if source.file_import_id.as_option().is_none() {
                    source.file_import_id = Some(
                        trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId {
                            value: file_import_id.clone(),
                        },
                    )
                    .into();
                }
                saved.availability = Some(v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_UNAVAILABLE.into());
                saved.settled_attempt = *attempt;
                saved.retry_floor = 0;
                saved.unavailable_reason = (*reason).into();
                saved.unavailable_retryable = *retryable;
                message.advance_revision()?;
                snapshots.push((
                    attachment_unavailable_change(
                        message.id.clone(),
                        attachment.clone(),
                        file_import_id.clone(),
                        *attempt,
                        *reason,
                        *retryable,
                    ),
                    message,
                    None,
                ));
            }
            ThreadAction::RetryAttachment { message, attachment } => {
                let mut message = self.attachment_message(message, attachment)?;
                let saved = provider_attachment_mut(&mut message, attachment)?;
                if saved.availability.as_ref().and_then(|value| value.as_known())
                    != Some(v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_UNAVAILABLE)
                    || saved.settled_attempt == 0
                {
                    return Err(ThreadError::AttachmentNotRetryable);
                }
                let floor = saved.settled_attempt;
                saved.availability = Some(v1::AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into());
                saved.retry_floor = floor;
                saved.unavailable_reason = FetchFailureReason::FETCH_FAILURE_REASON_UNSPECIFIED.into();
                saved.unavailable_retryable = false;
                message.advance_revision()?;
                snapshots.push((
                    attachment_retried_change(message.id.clone(), attachment.clone(), floor),
                    message,
                    None,
                ));
            }
            ThreadAction::Post {
                channel: path,
                content,
                labels,
            }
            | ThreadAction::PostWithSync {
                channel: path,
                content,
                labels,
                ..
            }
            | ThreadAction::CreateTask {
                channel: path,
                content,
                labels,
                ..
            } => {
                if self.thread_id.is_some() {
                    return Err(ThreadError::ThreadExists);
                }
                path.parse::<ChannelPath>()
                    .map_err(|_| ThreadError::Invalid("channel path"))?;
                channel = path;
                let mut root = new_message(&cmd.thread_id, &cmd.actor, content, labels)?;
                if let ThreadAction::PostWithSync { no_sync, .. } = &cmd.action {
                    root.no_sync = Some(*no_sync);
                }
                if let ThreadAction::CreateTask { needs, assignee, .. } = &cmd.action {
                    if needs.contains(&cmd.thread_id) {
                        return Err(ThreadError::Invalid("self-dependency"));
                    }
                    let mut task = Task::create(needs.clone());
                    if assignee.is_some() {
                        for event in task.decide(
                            &TaskCommand::Assign {
                                assignee: assignee.clone(),
                            },
                            &cmd.actor,
                            0,
                        )? {
                            task.apply(&event);
                        }
                    }
                    labels_mut(&mut root).insert("board.task".into(), task_status_as_str(&task).into());
                    snapshots.push((task_created_change(), root, Some(task)));
                } else {
                    snapshots.push((posted_change(), root, None));
                }
            }
            ThreadAction::ImportConnectorRoot {
                channel: path,
                content,
                labels,
                metadata,
                no_sync,
            } => {
                if self.thread_id.is_some() {
                    return Err(ThreadError::ThreadExists);
                }
                path.parse::<ChannelPath>()
                    .map_err(|_| ThreadError::Invalid("channel path"))?;
                channel = path;
                let mut root = new_message(&cmd.thread_id, &cmd.actor, content, labels)?;
                root.no_sync = Some(*no_sync);
                let mut metadata = metadata.clone();
                root.links = std::mem::take(&mut metadata.links);
                root.sync_import = metadata.into();
                snapshots.push((posted_change(), root, None));
            }
            ThreadAction::ImportSlackRoot {
                channel: path,
                content,
                key,
                origin,
                no_sync,
            } => {
                if self.thread_id.is_some() {
                    return Err(ThreadError::ThreadExists);
                }
                path.parse::<ChannelPath>()
                    .map_err(|_| ThreadError::Invalid("channel path"))?;
                channel = path;
                let mut root = new_message(&cmd.thread_id, &cmd.actor, content, &Labels::new())?;
                root.no_sync = Some(*no_sync);
                root.slack_origin = SlackImportMetadata {
                    key: key.clone(),
                    origin: origin.clone().into(),
                }
                .into();
                snapshots.push((posted_change(), root, None));
            }
            ThreadAction::StartVercelTask { root, start } => {
                let mut root = if let Some(root) = root {
                    if self.thread_id.is_some() {
                        return Err(ThreadError::ThreadExists);
                    }
                    root.channel
                        .parse::<ChannelPath>()
                        .map_err(|_| ThreadError::Invalid("channel path"))?;
                    channel = &root.channel;
                    let mut message = new_message(&cmd.thread_id, &cmd.actor, &root.content, &root.labels)?;
                    message.no_sync = Some(root.no_sync);
                    snapshots.push((posted_change(), message.clone(), None));
                    message
                } else {
                    if self.task().is_some() {
                        return Err(ThreadError::NoChange);
                    }
                    self.root()
                        .filter(|root| !root.is_deleted())
                        .ok_or(ThreadError::NoThread)?
                        .clone()
                };
                if start.needs.contains(&cmd.thread_id) {
                    return Err(TaskError::InvalidDependencies.into());
                }
                let mut task = Task::start_vercel(start)?;
                root.advance_revision()?;
                labels_mut(&mut root).insert("board.task".into(), task_status_as_str(&task).into());
                snapshots.push((task_attached_change(), root.clone(), Some(task.clone())));
                if !start.needs.is_empty() && start.needs == start.completed {
                    let ready = ready_task_event();
                    task.apply(&ready);
                    root.advance_revision()?;
                    labels_mut(&mut root).insert("board.task".into(), "ready".into());
                    snapshots.push((task_change(ready), root.clone(), Some(task.clone())));
                }
                if let Some(claim) = &start.claim {
                    let command = VercelTaskCommand::Claim {
                        lease_ms: claim.lease_ms,
                        token_hash: claim.token_hash.clone(),
                        if_revision: None,
                    };
                    let (_, events) = task.decide_vercel(&command, &cmd.actor, claim.now_ms)?;
                    for event in events {
                        task.apply(&event);
                        task.apply_vercel_metadata(&command, &event);
                        task.lease_is_workload = Some(cmd.actor_is_workload);
                        root.advance_revision()?;
                        labels_mut(&mut root).insert("board.task".into(), task_status_as_str(&task).into());
                        snapshots.push((task_change(event), root.clone(), Some(task.clone())));
                    }
                }
            }
            _ if self.thread_id.is_none() => return Err(ThreadError::NoThread),
            ThreadAction::HandoffTask { assignee } => {
                if assignee.trim().is_empty() {
                    return Err(ThreadError::Invalid("workload assignee"));
                }
                let mut root = self.writable(&cmd.thread_id, None)?;
                let mut task = self.task().cloned().unwrap_or_else(|| Task::create(BTreeSet::new()));
                if !task.bind_workload(assignee)? {
                    return Err(ThreadError::NoChange);
                }
                labels_mut(&mut root).insert("board.task".into(), task_status_as_str(&task).into());
                let change = if self.task().is_none() {
                    task_attached_change()
                } else {
                    task_change(assigned_task_event(Some(assignee.clone())))
                };
                snapshots.push((change, root, Some(task)));
            }
            ThreadAction::AttachTask => {
                if self.task().is_some() {
                    return Err(ThreadError::NoChange);
                }
                let mut root = self.root().ok_or(ThreadError::NoThread)?.clone();
                if root.is_deleted() {
                    return Err(ThreadError::Deleted);
                }
                let task = Task::create(BTreeSet::new());
                root.advance_revision()?;
                labels_mut(&mut root).insert("board.task".into(), task_status_as_str(&task).into());
                snapshots.push((task_attached_change(), root, Some(task)));
            }
            ThreadAction::React { message, emoji, remove } => {
                let target = self
                    .message(message)
                    .filter(|target| !target.is_deleted())
                    .ok_or(ThreadError::NoMessage)?;
                let content = emoji.as_str();
                self.conversation()
                    .check_reaction(message, content, &cmd.actor, *remove)?;
                let action = if *remove {
                    ConversationAction {
                        action: Some(ConversationActionCase::RemoveReaction(Box::new(
                            v1::ConversationRemoveReaction {
                                message: message.clone(),
                                content: content.into(),
                            },
                        ))),
                    }
                } else {
                    ConversationAction {
                        action: Some(ConversationActionCase::AddReaction(Box::new(
                            v1::ConversationAddReaction {
                                message: message.clone(),
                                content: content.into(),
                            },
                        ))),
                    }
                };
                snapshots.push((collaboration_change(action), target.clone(), None));
            }
            ThreadAction::Collaborate(action) => {
                if action.needs_management() && !cmd.can_write_locked {
                    return Err(ThreadError::Locked);
                }
                validate_conversation(self.conversation(), self, action, &cmd.actor)?;
                let message = self.writable(action.message(&cmd.thread_id), None)?;
                snapshots.push((collaboration_change(action.clone()), message, None));
            }
            ThreadAction::ImportConnectorReply {
                id,
                content,
                labels,
                metadata,
                no_sync,
                after,
                reply_to,
            } => {
                let root = self
                    .root()
                    .filter(|root| !root.is_deleted())
                    .ok_or(ThreadError::NoThread)?;
                if id.is_empty() || self.message(id).is_some() {
                    return Err(ThreadError::MessageExists);
                }
                if after
                    .as_ref()
                    .is_some_and(|after| Some(after) != self.message_order.last())
                {
                    return Err(ThreadError::ReplyConflict);
                }
                if reply_to
                    .as_ref()
                    .is_some_and(|reply_to| self.message(reply_to).is_none())
                {
                    return Err(ThreadError::NoMessage);
                }
                if let Some(origin) = metadata.origin.as_option() {
                    let owner_actor = cmd.actor.split_once('+').map(|(owner, _)| owner);
                    let linked = root
                        .sync_import
                        .as_option()
                        .filter(|stored| {
                            stored.key.as_option() == metadata.key.as_option()
                                && root.author.split_once('+').map(|(owner, _)| owner) == owner_actor
                        })
                        .and_then(|metadata| metadata.origin.as_option());
                    let imported = linked.is_some_and(|linked| {
                        linked.thread() == origin.thread() || linked.subthread() == Some(origin.thread())
                    }) || root.slack_origin.as_option().is_some_and(|stored| {
                        stored.key.as_str() == metadata.key.as_option().map_or("", |key| key.value.as_str())
                            && stored
                                .origin
                                .as_option()
                                .is_some_and(|saved| saved.thread == origin.thread)
                            && root.author.split_once('+').map(|(owner, _)| owner) == owner_actor
                    });
                    let copied = owner_actor
                        .map(|owner| owner.replace("%2B", "+").replace("%25", "%"))
                        .map(|owner| trogonai_board_proto::v1::PrincipalId { value: owner })
                        .is_some_and(|owner| {
                            self.connector_delivery()
                                .external(&owner)
                                .iter()
                                .any(|(target, external)| {
                                    target.key() == metadata.key.as_option().map_or("", |key| key.value.as_str())
                                        && (external.as_str() == origin.thread()
                                            || Some(external.as_str()) == origin.subthread())
                                })
                        });
                    if !imported && !copied {
                        return Err(ThreadError::Invalid("connector reply source"));
                    }
                    if self.messages.iter().any(|entry| {
                        entry.message.as_option().is_some_and(|message| {
                            message.sync_import.as_option().is_some_and(|stored| {
                                stored.key.as_option() == metadata.key.as_option()
                                    && stored.origin.as_option().is_some_and(|stored| {
                                        stored.subthread().unwrap_or(stored.thread())
                                            == origin.subthread().unwrap_or(origin.thread())
                                            && stored.message() == origin.message()
                                    })
                            }) || message.slack_origin.as_option().is_some_and(|stored| {
                                stored.key == metadata.key.as_option().map_or("", |key| key.value.as_str())
                                    && stored.origin.as_option().is_some_and(|saved| {
                                        saved.thread == origin.subthread().unwrap_or(origin.thread())
                                            && saved.message == origin.message()
                                    })
                            })
                        })
                    }) {
                        return Err(ThreadError::MessageExists);
                    }
                }
                let mut message = new_message(id, &cmd.actor, content, labels)?;
                message.no_sync = Some(*no_sync);
                message.reply_to.clone_from(reply_to);
                let mut metadata = metadata.clone();
                message.links = std::mem::take(&mut metadata.links);
                message.sync_import = metadata.into();
                snapshots.push((posted_change(), message, None));
            }
            ThreadAction::ImportSlackReply {
                id,
                content,
                key,
                origin,
                no_sync,
            } => {
                let root = self.root().ok_or(ThreadError::NoThread)?;
                if root.is_deleted() {
                    return Err(ThreadError::Deleted);
                }
                let metadata = root
                    .slack_origin
                    .as_option()
                    .ok_or(ThreadError::Invalid("Slack reply root"))?;
                if metadata.key != *key
                    || metadata
                        .origin
                        .as_option()
                        .is_none_or(|saved| saved.channel != origin.channel || saved.thread != origin.thread)
                {
                    return Err(ThreadError::Invalid("Slack reply source"));
                }
                if id.is_empty() {
                    return Err(ThreadError::Invalid("message id"));
                }
                if self.message(id).is_some()
                    || self.messages.iter().any(|entry| {
                        entry.message.as_option().is_some_and(|message| {
                            message.slack_origin.as_option().is_some_and(|metadata| {
                                metadata.key == *key && metadata.origin.as_option() == Some(origin)
                            })
                        })
                    })
                {
                    return Err(ThreadError::MessageExists);
                }
                let mut message = new_message(id, &cmd.actor, content, &Labels::new())?;
                message.no_sync = Some(*no_sync);
                message.slack_origin = SlackImportMetadata {
                    key: key.clone(),
                    origin: origin.clone().into(),
                }
                .into();
                snapshots.push((posted_change(), message, None));
            }
            ThreadAction::Reply {
                id,
                no_sync,
                reply_to,
                after,
                content,
                labels,
            } => {
                let mut message = self.new_reply(id, &cmd.actor, content, labels)?;
                if after.as_ref().is_some_and(|id| Some(id) != self.message_order.last()) {
                    return Err(ThreadError::ReplyConflict);
                }
                if reply_to.as_ref().is_some_and(|target| self.message(target).is_none()) {
                    return Err(ThreadError::NoMessage);
                }
                message.no_sync = *no_sync;
                message.reply_to.clone_from(reply_to);
                snapshots.push((posted_change(), message, None));
            }
            ThreadAction::Edit {
                id,
                if_revision,
                content,
            } => {
                validate_content(content)?;
                let mut message = self.writable(id, *if_revision)?;
                message.replace_content(content);
                snapshots.push((edited_change(), message, None));
            }
            ThreadAction::ConnectorLinks { id, links } => {
                let mut message = self
                    .message(id)
                    .filter(|message| !message.is_deleted())
                    .ok_or(ThreadError::NoMessage)?
                    .clone();
                message.links.clone_from(links);
                if let Some(metadata) = sync_import_mut(&mut message) {
                    metadata.links.clear();
                }
                snapshots.push((linked_change(), message, None));
            }
            ThreadAction::ImportConnectorChange { .. } => {
                return Err(ThreadError::Invalid("connector change"));
            }
            ThreadAction::EditTaskRoot {
                id,
                if_revision,
                content,
            } => {
                if id != &cmd.thread_id {
                    return Err(ThreadError::Invalid("task root"));
                }
                let mut task = self.task().cloned().ok_or(ThreadError::NoTask)?;
                validate_content(content)?;
                let mut message = self.writable(id, Some(*if_revision))?;
                message.replace_content(content);
                if let Some(hold) = task.hold_after_edit() {
                    snapshots.push((edited_change(), message.clone(), None));
                    message.advance_revision()?;
                    labels_mut(&mut message).insert("board.task".into(), task_status_as_str(&task).into());
                    snapshots.push((task_change(hold), message, Some(task)));
                } else {
                    snapshots.push((edited_change(), message, None));
                }
            }
            ThreadAction::Delete { id, if_revision } => {
                let mut message = self.writable(id, *if_revision)?;
                message.content = Default::default();
                mentions_mut(&mut message).clear();
                labels_mut(&mut message).clear();
                snapshots.push((deleted_change(), message, None));
            }
            ThreadAction::Labels { id, changes } => {
                if changes.is_empty() {
                    return Err(ThreadError::Invalid("empty label changes"));
                }
                let mut message = self.writable(id, None)?;
                let mut touched = BTreeSet::new();
                for change in changes {
                    validate_label(&change.key)?;
                    if !touched.insert(&change.key) {
                        return Err(ThreadError::Invalid("duplicate label key"));
                    }
                    let current = labels(&message).get(&change.key);
                    let matched = match &change.condition {
                        LabelCondition::Any => true,
                        LabelCondition::Absent => current.is_none(),
                        LabelCondition::Equal(value) => current == Some(value),
                    };
                    if !matched {
                        return Err(ThreadError::LabelConflict(change.key.clone()));
                    }
                    if let Some(value) = &change.value {
                        labels_mut(&mut message).insert(change.key.clone(), value.clone());
                    } else {
                        labels_mut(&mut message).remove(&change.key);
                    }
                }
                snapshots.push((labels_changed_change(), message, None));
            }
            ThreadAction::VercelLabels { id, changes, expected } => {
                let mut message = self.writable(id, None)?;
                for (key, value) in expected {
                    if labels(&message).get(key) != value.as_ref() {
                        return Err(ThreadError::LabelConflict(key.clone()));
                    }
                }
                for (key, value) in changes {
                    validate_label(key)?;
                    match value {
                        Some(value) => {
                            labels_mut(&mut message).insert(key.clone(), value.clone());
                        }
                        None => {
                            labels_mut(&mut message).remove(key);
                        }
                    }
                }
                snapshots.push((labels_changed_change(), message, None));
            }
            ThreadAction::Task { .. } | ThreadAction::ClaimReady { .. } | ThreadAction::VercelTask { .. } => {
                let mut root = self.root().ok_or(ThreadError::NoThread)?.clone();
                if root.is_deleted() {
                    return Err(ThreadError::Deleted);
                }
                let mut task = self.task().cloned().ok_or(ThreadError::NoTask)?;
                let (command, events, vercel) = match &cmd.action {
                    ThreadAction::Task { command, now_ms } => {
                        if cmd.actor_is_workload
                            && let TaskCommand::AnswerPermission { cancelled, .. } = command
                            && (!cancelled
                                || task.lease_is_workload != Some(true)
                                || !task.can_manage_native_lease(&cmd.actor, *now_ms))
                        {
                            return Err(ThreadError::Task(crate::task::TaskError::StaleLease));
                        }
                        (command.clone(), task.decide(command, &cmd.actor, *now_ms)?, None)
                    }
                    ThreadAction::ClaimReady {
                        if_revision,
                        lease_ms,
                        now_ms,
                    } => {
                        if root.revision != *if_revision {
                            return Err(ThreadError::RevisionConflict);
                        }
                        let command = TaskCommand::Claim { lease_ms: *lease_ms };
                        let events = task.decide(&command, &cmd.actor, *now_ms)?;
                        (command, events, None)
                    }
                    ThreadAction::VercelTask { command, now_ms } => {
                        if let VercelTaskCommand::Claim {
                            if_revision: Some(revision),
                            ..
                        } = command
                            && root.revision != *revision
                        {
                            return Err(ThreadError::RevisionConflict);
                        }
                        let (native, events) = task.decide_vercel(command, &cmd.actor, *now_ms)?;
                        (native, events, Some(command))
                    }
                    _ => unreachable!(),
                };
                if vercel.is_none()
                    && task.lease_is_workload.is_some_and(|kind| kind != cmd.actor_is_workload)
                    && command.lease_epoch().is_some()
                {
                    return Err(ThreadError::Task(crate::task::TaskError::StaleLease));
                }
                // Both events belong to this thread. Append them in one guarded batch,
                // keeping the task completion last so it owns the command receipt.
                if let TaskCommand::CompleteWithReply { id, markdown, .. } = &command {
                    if markdown.trim().is_empty() {
                        return Err(ThreadError::Invalid("empty task reply"));
                    }
                    let content = Content {
                        markdown: markdown.clone(),
                        ..Default::default()
                    };
                    let message = self.new_reply(id, &cmd.actor, &content, &Labels::new())?;
                    snapshots.push((posted_change(), message, None));
                }
                for mut event in events {
                    // Keep the original request fingerprint, but redact before building both
                    // the stored transition and the task snapshot.
                    if !live_run_details
                        && let Some(TaskEventCase::LiveRunRecorded(recorded)) = &mut event.event
                        && let Some(run) = recorded.live_run.as_option_mut()
                    {
                        *run = v1::TaskLiveRun {
                            agent: run.agent.take(),
                            liveness: run.liveness.take(),
                            ..Default::default()
                        };
                    }
                    let only_position = matches!(event.event.as_ref(),Some(TaskEventCase::DependencyChanged(change)) if task.completed_needs().contains(&change.dependency)==change.completed);
                    task.apply(&event);
                    if let Some(command) = vercel {
                        task.apply_vercel_metadata(command, &event);
                    }
                    if matches!(event.event.as_ref(), Some(TaskEventCase::Claimed(_))) {
                        task.lease_is_workload = Some(cmd.actor_is_workload);
                    } else if !task_status_claimed(&task) {
                        task.lease_is_workload = None;
                    }
                    if matches!(
                        event.event.as_ref(),
                        Some(TaskEventCase::Completed(_) | TaskEventCase::Failed(_) | TaskEventCase::Canceled(_))
                    ) {
                        let (epoch, disposition) = match command {
                            TaskCommand::Complete { epoch } | TaskCommand::CompleteWithReply { epoch, .. } => {
                                (epoch, WorkDisposition::ExecutionCompleted)
                            }
                            TaskCommand::Fail { epoch, .. } => (epoch, WorkDisposition::Failed),
                            TaskCommand::Cancel => (task.attempts(), WorkDisposition::Canceled),
                            TaskCommand::FinishReview { epoch, accepted } => (
                                epoch,
                                if accepted {
                                    WorkDisposition::ReviewAccepted
                                } else {
                                    WorkDisposition::ReviewClosed
                                },
                            ),
                            _ => {
                                return Err(ThreadError::Invalid("completion requires a fenced terminal command"));
                            }
                        };
                        task.completion = WorkCompletion {
                            actor: cmd.actor.clone(),
                            workload: cmd.actor_is_workload,
                            epoch,
                            disposition: disposition.into(),
                        }
                        .into();
                    } else if !matches!(event.event.as_ref(), Some(TaskEventCase::DependencyChanged(_))) {
                        task.completion = Default::default();
                    }
                    if !only_position {
                        root.advance_revision()?;
                    }
                    labels_mut(&mut root).insert("board.task".into(), task_status_as_str(&task).into());
                    snapshots.push((task_change(event), root.clone(), Some(task.clone())));
                }
            }
        }
        let mut events: Vec<_> = snapshots
            .into_iter()
            .map(|(change, message, task)| {
                let root_labels = if message.id == cmd.thread_id {
                    labels_to_map(labels(&message))
                } else {
                    self.root().map(|root| labels_to_map(labels(root))).unwrap_or_default()
                };
                ThreadEvent {
                    thread_id: cmd.thread_id.clone(),
                    channel: channel.into(),
                    actor: cmd.actor.clone(),
                    actor_profile: cmd.actor_profile.clone().into(),
                    sync_from: match &cmd.action {
                        ThreadAction::ImportConnectorRoot { metadata, .. }
                        | ThreadAction::ImportConnectorReply { metadata, .. } => metadata.from.as_option().cloned(),
                        _ => None,
                    }
                    .into(),
                    connector_actor: match &cmd.action {
                        ThreadAction::ImportConnectorRoot { metadata, .. }
                        | ThreadAction::ImportConnectorReply { metadata, .. } => metadata.author.as_option().cloned(),
                        _ => None,
                    }
                    .into(),
                    actor_is_workload: Some(cmd.actor_is_workload),
                    change: change.into(),
                    message: message.into(),
                    root_labels: labels_from_map(root_labels).into(),
                    task: task.into(),
                    receipt: Default::default(),
                }
            })
            .collect();
        if let (Some(key), Some(last)) = (&cmd.idempotency_key, events.last_mut()) {
            last.receipt = Receipt {
                key: key.clone(),
                actor_is_workload: matches!(cmd.action, ThreadAction::Task { .. } | ThreadAction::ClaimReady { .. })
                    .then_some(cmd.actor_is_workload),
                fingerprint: fingerprint.to_vec(),
                message_id: last
                    .message
                    .as_option()
                    .map_or("", |message| message.id.as_str())
                    .to_owned(),
                revision: last.message.as_option().map_or(0, |message| message.revision),
            }
            .into();
        }
        Ok(events)
    }
}

fn ready_task_event() -> TaskEvent {
    TaskEvent {
        event: Some(TaskEventCase::Ready(Box::default())),
    }
}

fn assigned_task_event(assignee: Option<String>) -> TaskEvent {
    TaskEvent {
        event: Some(TaskEventCase::Assigned(Box::new(v1::TaskAssignedEvent { assignee }))),
    }
}

impl trogon_decider::StateSnapshot for ThreadState {
    type Payload = state_v1::ThreadStateSnapshot;
}

impl AsRef<Self> for ThreadState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl trogon_decider_runtime::SnapshotType for ThreadState {
    type Error = trogon_decider_runtime::InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<trogon_decider_runtime::SnapshotTypeName, Self::Error> {
        <state_v1::ThreadStateSnapshot as trogon_decider_runtime::SnapshotType>::snapshot_type()
    }
}

impl Evolve<ThreadEvent> for ThreadState {
    type Error = ThreadError;

    fn evolve(self, event: &ThreadEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.change.change.as_ref() {
            Some(ThreadChangeCase::TransferFenceAcquired(fence)) => {
                if state.transfer_fence.is_some()
                    || state.task().is_some()
                    || state.closed_transfer_fences.contains(&fence.transfer_id)
                    || state
                        .declined_transfer_fences
                        .iter()
                        .any(|prior| prior.transfer_id == fence.transfer_id)
                {
                    return Err(ThreadError::Invalid("transfer fence acquisition"));
                }
                state.0.transfer_fence = Some(fence.transfer_id.clone());
                return Ok(state);
            }
            Some(ThreadChangeCase::TransferFenceDeclined(fence)) => {
                if fence.reason == v1::transfer_fence_declined::Reason::Unspecified
                    || state.transfer_fence.is_some()
                    || state.closed_transfer_fences.contains(&fence.transfer_id)
                    || state
                        .declined_transfer_fences
                        .iter()
                        .any(|prior| prior.transfer_id == fence.transfer_id)
                {
                    return Err(ThreadError::Invalid("transfer fence refusal"));
                }
                state.0.declined_transfer_fences.push(*fence.clone());
                return Ok(state);
            }
            Some(ThreadChangeCase::TransferFenceReleased(fence)) => {
                if state.closed_transfer_fences.contains(&fence.transfer_id)
                    || state
                        .declined_transfer_fences
                        .iter()
                        .any(|declined| declined.transfer_id == fence.transfer_id)
                {
                    return Err(ThreadError::Invalid("transfer fence release"));
                }
                if state.transfer_fence.as_deref() == Some(fence.transfer_id.as_str()) {
                    state.0.transfer_fence = None;
                }
                state.0.closed_transfer_fences.push(fence.transfer_id.clone());
                return Ok(state);
            }
            _ => {}
        }
        let event_message = event.message.as_option().ok_or(ThreadError::NoMessage)?;
        if event_message.id.is_empty() {
            return Err(ThreadError::Invalid("message id"));
        }
        if let Some(receipt) = event.receipt.as_option() {
            check_receipt(receipt, event_message)?;
            if receipt.revision != event_message.revision {
                return Err(ThreadError::Invalid("message receipt revision"));
            }
        }
        if state.thread_id.is_none() {
            if event_message.id != event.thread_id
                || !matches!(
                    event.change.as_option().and_then(|change| change.change.as_ref()),
                    Some(ThreadChangeCase::Posted(_) | ThreadChangeCase::TaskCreated(_))
                )
            {
                return Err(ThreadError::Invalid("thread creation event"));
            }
            event
                .channel
                .parse::<ChannelPath>()
                .map_err(|_| ThreadError::Invalid("channel path"))?;
            state.0.thread_id = Some(event.thread_id.clone());
            state.0.channel = Some(event.channel.clone());
        } else if state.thread_id.as_ref() != Some(&event.thread_id) || state.channel.as_ref() != Some(&event.channel) {
            return Err(ThreadError::Invalid("event stream"));
        }
        if let Some(ThreadChangeCase::ConnectorDelivery(change)) =
            event.change.as_option().and_then(|change| change.change.as_ref())
        {
            let delivery = change
                .delivery
                .as_option()
                .ok_or(ThreadError::Invalid("connector receipt event"))?;
            let root = state.root();
            let saved = state.message(&event_message.id);
            if event.actor_is_workload != Some(true)
                || event.actor != delivery.owner().value.replace('%', "%25").replace('+', "%2B")
                || root.is_none_or(MessageExt::is_deleted)
                || saved.is_none_or(|saved| saved != event_message || saved.is_deleted())
                || event.task.is_set()
                || event.receipt.is_set()
                || event.sync_from.is_set()
                || event.connector_actor.is_set()
                || root.is_none_or(|root| {
                    labels_to_map(labels(root)) != event.root_labels.as_option().map(labels_to_map).unwrap_or_default()
                })
            {
                return Err(ThreadError::Invalid("connector receipt event"));
            }
        }
        let change = event.change.as_option().and_then(|change| change.change.as_ref());
        let is_new = matches!(
            change,
            Some(ThreadChangeCase::Posted(_) | ThreadChangeCase::TaskCreated(_))
        );
        match (is_new, state.message(&event_message.id)) {
            (false, Some(old))
                if matches!(change, Some(ThreadChangeCase::ConnectorDelivery(_)))
                    && old == event_message
                    && !old.is_deleted() => {}
            (false, Some(old))
                if old == event_message
                    && matches!(event.change().and_then(|c|c.task_event()).and_then(|e|e.case()),Some(TaskEventCase::DependencyChanged(change)) if state.task().is_some_and(|t|t.completed_needs().contains(&change.dependency)==change.completed)) =>
                {}
            (true, None) if event_message.revision == 1 => {
                state.0.message_order.push(event_message.id.clone());
            }
            (false, Some(old))
                if matches!(change, Some(ThreadChangeCase::Linked(_))) && !old.is_deleted() && {
                    let mut expected = old.clone();
                    expected.links.clone_from(&event_message.links);
                    // A connector link change records the source revision it came from.
                    let context = event_message
                        .sync_import
                        .as_option()
                        .and_then(|metadata| metadata.origin.as_option())
                        .map(|origin| origin.context.clone());
                    if let Some(metadata) = sync_import_mut(&mut expected) {
                        metadata.links.clear();
                        if let (Some(origin), Some(context)) = (metadata.origin.as_option_mut(), context) {
                            origin.context = context;
                        }
                    }
                    expected == *event_message
                } => {}
            (false, Some(old))
                if matches!(
                    change,
                    Some(ThreadChangeCase::Collaboration(collaboration))
                        if matches!(
                            collaboration.action.as_option().and_then(|action| action.action.as_ref()),
                            Some(ConversationActionCase::AddReaction(_) | ConversationActionCase::RemoveReaction(_))
                        )
                ) && old == event_message
                    && !old.is_deleted() => {}
            (false, Some(old)) if old.revision.checked_add(1) == Some(event_message.revision) && !old.is_deleted() => {}
            _ => return Err(ThreadError::RevisionConflict),
        }
        match change {
            Some(ThreadChangeCase::ConnectorDelivery(delivery)) => {
                state.connector_delivery_mut().apply(
                    &event_message.id,
                    delivery
                        .delivery
                        .as_option()
                        .ok_or(ThreadError::Invalid("connector receipt event"))?,
                )?;
            }
            Some(ThreadChangeCase::Collaboration(collaboration)) => {
                state.conversation_mut().apply(
                    collaboration
                        .action
                        .as_option()
                        .ok_or(ThreadError::Invalid("collaboration event"))?,
                    &event.actor,
                );
            }
            Some(ThreadChangeCase::Deleted(_)) => state.conversation_mut().forget(&event_message.id),
            _ => {}
        }
        if let Some(task) = event.task.as_option() {
            if state.transfer_fence.is_some()
                || (event_message.id != event.thread_id && state.root().is_none_or(MessageExt::is_deleted))
            {
                return Err(ThreadError::Invalid("task root"));
            }
            state.0.task = task.clone().into();
        }
        if event_message.id == event.thread_id && event_message.is_deleted() {
            state.0.task = Default::default();
        }
        state.insert_message(event_message.id.clone(), event_message.clone());
        if let Some(receipt) = event.receipt.as_option() {
            state.insert_receipt(event.actor.clone(), receipt.key.clone(), receipt.clone());
        }
        Ok(state)
    }
}

impl Terminal for ThreadState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

/// Retention is a property of the writer, independent of the caller's command.
pub struct ThreadWrite<'a> {
    pub command: &'a ThreadCommand,
    pub live_run_details: bool,
}

impl Decider for ThreadWrite<'_> {
    type StreamId = str;
    type State = ThreadState;
    type Event = ThreadEvent;
    type DecideError = ThreadError;
    const WRITE_PRECONDITION: WritePrecondition = ThreadCommand::WRITE_PRECONDITION;

    fn stream_id(&self) -> &str {
        self.command.stream_id()
    }

    fn decide(state: Active<ThreadState>, write: &Self) -> Result<Decision<Self>, ThreadError> {
        let events = state.decide_with_retention(write.command, write.live_run_details)?;
        Ok(Decision::events(Events::from_vec(events).ok_or(ThreadError::NoChange)?))
    }
}

impl Decider for ThreadCommand {
    type StreamId = str;
    type State = ThreadState;
    type Event = ThreadEvent;
    type DecideError = ThreadError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.thread_id
    }

    fn decide(state: Active<ThreadState>, command: &Self) -> Result<Decision<Self>, ThreadError> {
        let events = Events::from_vec(state.decide(command)?).ok_or(ThreadError::NoChange)?;
        Ok(Decision::events(events))
    }
}

#[cfg(test)]
mod tests;
