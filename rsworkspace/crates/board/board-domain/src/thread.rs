use std::collections::{BTreeMap, BTreeSet};

use crate::board::{ChannelPath, ConnectorKey};
use crate::conversation::ConversationAction;
pub use crate::thread_error::ThreadError;
mod connector_actor;
mod connector_copy;
mod connector_delivery;
mod connector_delivery_state;
mod connector_files;
mod connector_target;
pub use connector_copy::ConnectorCopy;
pub use connector_delivery::{ConnectorDelivery, ConnectorDeliveryAction, ConnectorSyncCause, ConnectorTargetKind};
pub use connector_delivery_state::ConnectorDeliveryState;
pub use connector_files::ConnectorFiles;
pub use connector_target::ConnectorTarget;
mod connector_origin;
pub use connector_actor::{ConnectorActor, ConnectorActorError, ConnectorActorInput, ConnectorActorKind};
mod connector_link;
pub use connector_link::{
    ConnectorLink, ConnectorLinkError, ConnectorLinkFileInput, ConnectorLinkInput, ConnectorLinkSnapshotInput,
};
mod connector_import_metadata;
pub use connector_import_metadata::ConnectorImportMetadata;
mod conversation_validation;
pub use crate::constants::VERCEL_POST_KEY_PREFIX;
pub use connector_origin::{ConnectorOrigin, ConnectorOriginError, ConnectorOriginInput};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Events, Evolve,
    WritePrecondition,
};

use crate::task::{
    Task, TaskCommand, TaskError, TaskEvent, VercelTaskCommand, VercelTaskStart, WorkCompletion, WorkDisposition,
};

pub type Labels = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub schema: String,
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub content_type: String,
    pub size: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Content {
    pub markdown: String,
    #[serde(default)]
    pub blocks: Vec<Block>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackImportOrigin {
    pub channel: String,
    pub thread: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackImportMetadata {
    pub key: String,
    pub origin: SlackImportOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_sync: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slack_origin: Option<SlackImportMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_import: Option<ConnectorImportMetadata>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mentioned_actors: BTreeMap<String, ConnectorActor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<ConnectorLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    pub revision: u64,
    pub content: Option<Content>,
    pub labels: Labels,
    pub mentions: BTreeSet<String>,
}

impl Message {
    pub fn mentioned_profiles(&self) -> impl Iterator<Item = (&String, &ConnectorActor)> {
        self.mentioned_actors.iter().chain(
            self.sync_import
                .iter()
                .flat_map(|metadata| metadata.mentioned.iter())
                .filter(|(actor, _)| !self.mentioned_actors.contains_key(*actor)),
        )
    }

    pub fn connector_links(&self) -> &[ConnectorLink] {
        if self.links.is_empty() {
            self.sync_import.as_ref().map_or(&[], |metadata| &metadata.links)
        } else {
            &self.links
        }
    }

    pub fn is_deleted(&self) -> bool {
        self.content.is_none()
    }

    fn replace_content(&mut self, content: &Content) {
        self.mentions = mentioned_handles(&content.markdown);
        let mut replacement = content.clone();
        if let Some(current) = &mut self.content {
            replacement.attachments = std::mem::take(&mut current.attachments);
        }
        self.content = Some(replacement);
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
    Collaborate(crate::conversation::ConversationAction),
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
            action => serde_json::to_vec(action),
        }
        .map_err(|_| ThreadError::Invalid("command serialization"))?;
        Ok(Sha256::digest(bytes).into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActorProfile {
    pub name: String,
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_repository_id: Option<String>,
}

impl ActorProfile {
    pub fn with_workflow(details: Option<&Self>, repository: &str, repository_id: &str) -> Self {
        Self {
            name: details.map_or_else(|| repository.to_owned(), |details| details.name.clone()),
            avatar: details.and_then(|details| details.avatar.clone()),
            workflow_repository: Some(repository.to_owned()),
            workflow_repository_id: Some(repository_id.to_owned()),
        }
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

impl ThreadCommand {
    pub fn is_vercel_post(&self) -> bool {
        self.idempotency_key
            .as_deref()
            .is_some_and(|key| key.starts_with(VERCEL_POST_KEY_PREFIX))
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadChange {
    ConnectorDelivery(ConnectorDelivery),
    Collaboration(crate::conversation::ConversationAction),
    Posted,
    Edited,
    Linked,
    Deleted,
    LabelsChanged,
    TaskCreated,
    TaskAttached,
    Task(TaskEvent),
}

impl ThreadChange {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ConnectorDelivery(delivery) => delivery.kind(),
            Self::Collaboration(action) => action.kind(),
            Self::Posted => "message.posted",
            Self::Edited => "message.edited",
            Self::Linked => "message.linked",
            Self::Deleted => "message.deleted",
            Self::LabelsChanged => "labels.changed",
            Self::TaskCreated => "task.created",
            Self::TaskAttached => "task.attached",
            Self::Task(event) => event.kind(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    actor_is_workload: Option<bool>,
    fingerprint: [u8; 32],
    pub message_id: String,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadEvent {
    pub thread_id: String,
    pub channel: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_is_workload: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_profile: Option<ActorProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_from: Option<ConnectorKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_actor: Option<ConnectorActor>,
    pub change: ThreadChange,
    pub message: Message,
    pub root_labels: Labels,
    pub task: Option<Task>,
    pub receipt: Option<Receipt>,
}

impl ThreadEvent {
    pub fn effective_labels(&self) -> Labels {
        let mut labels = self.message.labels.clone();
        labels.extend(self.root_labels.clone());
        labels
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadState {
    #[serde(default, skip_serializing_if = "ConnectorDeliveryState::is_empty")]
    pub connector_delivery: ConnectorDeliveryState,
    #[serde(default)]
    pub conversation: crate::conversation::Conversation,
    pub thread_id: Option<String>,
    pub channel: Option<String>,
    pub messages: BTreeMap<String, Message>,
    pub message_order: Vec<String>,
    pub task: Option<Task>,
    receipts: BTreeMap<String, BTreeMap<String, Receipt>>,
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

fn new_message(id: &str, actor: &str, content: &Content, labels: &Labels) -> Result<Message, ThreadError> {
    validate_content(content)?;
    for key in labels.keys() {
        validate_label(key)?;
    }
    Ok(Message {
        no_sync: None,
        slack_origin: None,
        sync_import: None,
        mentioned_actors: BTreeMap::new(),
        links: Vec::new(),
        id: id.into(),
        author: actor.into(),
        reply_to: None,
        revision: 1,
        content: Some(content.clone()),
        labels: labels.clone(),
        mentions: mentioned_handles(&content.markdown),
    })
}

impl ThreadState {
    pub fn receipt_message_id(&self, actor: &str, key: &str) -> Option<&str> {
        self.receipts
            .get(actor)?
            .get(key)
            .map(|receipt| receipt.message_id.as_str())
    }

    pub fn root(&self) -> Option<&Message> {
        self.thread_id.as_ref().and_then(|id| self.messages.get(id))
    }

    pub fn visible_event(&self, event: &ThreadEvent) -> Result<ThreadEvent, ThreadError> {
        if self.thread_id.as_ref() != Some(&event.thread_id) {
            return Err(ThreadError::Invalid("event thread"));
        }
        let mut visible = event.clone();
        visible.receipt = None;
        if let Some(task) = &mut visible.task {
            task.redact_claim_token_hash();
        }
        let latest = self.messages.get(&event.message.id).ok_or(ThreadError::NoMessage)?;
        if latest.is_deleted() {
            visible.message = latest.clone();
            visible.task = None;
            // Task transitions may carry an assignment, dependency, or failure reason.
            if matches!(visible.change, ThreadChange::Task(_) | ThreadChange::Collaboration(_)) {
                visible.change = ThreadChange::Deleted;
            }
        }
        if self.root().is_some_and(Message::is_deleted) {
            visible.root_labels.clear();
        }
        Ok(visible)
    }

    fn writable(&self, id: &str, expected: Option<u64>) -> Result<Message, ThreadError> {
        let message = self.messages.get(id).ok_or(ThreadError::NoMessage)?;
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
        if let Some(receipt) = self.receipts.get(&cmd.actor).and_then(|by_key| by_key.get(key)) {
            if receipt.fingerprint != fingerprint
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

    pub fn decide(&self, cmd: &ThreadCommand) -> Result<Vec<ThreadEvent>, ThreadError> {
        if cmd.actor.trim().is_empty() {
            return Err(ThreadError::Invalid("actor"));
        }
        if cmd.thread_id.is_empty() || self.thread_id.as_ref().is_some_and(|id| id != &cmd.thread_id) {
            return Err(ThreadError::Invalid("thread id"));
        }
        if self.task.as_ref().is_some_and(Task::workload_only)
            && !cmd.actor_is_workload
            && matches!(
                &cmd.action,
                ThreadAction::ClaimReady { .. }
                    | ThreadAction::VercelTask {
                        command: VercelTaskCommand::Claim { .. }
                            | VercelTaskCommand::Renew { .. }
                            | VercelTaskCommand::Release { .. }
                            | VercelTaskCommand::Complete { .. }
                            | VercelTaskCommand::Fail { .. }
                            | VercelTaskCommand::Block { proof: Some(_), .. },
                        ..
                    }
                    | ThreadAction::Task {
                        command: TaskCommand::Claim { .. }
                            | TaskCommand::Renew { .. }
                            | TaskCommand::Release { .. }
                            | TaskCommand::Complete { .. }
                            | TaskCommand::FinishReview { .. }
                            | TaskCommand::Fail { .. }
                            | TaskCommand::Block { epoch: Some(_), .. },
                        ..
                    }
            )
        {
            return Err(ThreadError::WorkloadRequired);
        }
        let fingerprint = if cmd.idempotency_key.is_some() {
            cmd.fingerprint()?
        } else {
            [0; 32]
        };
        self.prior_receipt(cmd, fingerprint)?;
        if !cmd.can_write_locked && self.conversation.locked {
            return Err(ThreadError::Locked);
        }
        if let ThreadAction::ImportConnectorChange {
            channel,
            action,
            from,
            author,
            mentioned,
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
            let mut inner = cmd.clone();
            inner.action = action.as_ref().clone();
            let mut events = self.decide(&inner)?;
            for event in &mut events {
                event.sync_from.clone_from(from);
                event.connector_actor = Some(author.clone());
                if let Some(metadata) = &mut event.message.sync_import {
                    metadata.mentioned.extend(mentioned.clone());
                } else {
                    event.message.mentioned_actors.extend(mentioned.clone());
                }
            }
            return Ok(events);
        }
        let mut channel = self.channel.as_deref().unwrap_or("");
        let mut snapshots = Vec::new();
        match &cmd.action {
            ThreadAction::RecordConnectorDelivery { message, delivery } => {
                if !cmd.actor_is_workload
                    || cmd.actor != delivery.owner().as_str().replace('%', "%25").replace('+', "%2B")
                {
                    return Err(ThreadError::Invalid("connector receipt owner"));
                }
                let message = self
                    .messages
                    .get(message)
                    .filter(|message| !message.is_deleted())
                    .ok_or(ThreadError::NoMessage)?
                    .clone();
                let mut state = self.connector_delivery.clone();
                if !state.apply(&message.id, delivery)? {
                    return Err(ThreadError::NoChange);
                }
                snapshots.push((ThreadChange::ConnectorDelivery(delivery.clone()), message, None));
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
                    root.labels.insert("board.task".into(), task.status().as_str().into());
                    snapshots.push((ThreadChange::TaskCreated, root, Some(task)));
                } else {
                    snapshots.push((ThreadChange::Posted, root, None));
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
                root.sync_import = Some(metadata);
                snapshots.push((ThreadChange::Posted, root, None));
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
                root.slack_origin = Some(SlackImportMetadata {
                    key: key.clone(),
                    origin: origin.clone(),
                });
                snapshots.push((ThreadChange::Posted, root, None));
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
                    snapshots.push((ThreadChange::Posted, message.clone(), None));
                    message
                } else {
                    if self.task.is_some() {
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
                root.labels.insert("board.task".into(), task.status().as_str().into());
                snapshots.push((ThreadChange::TaskAttached, root.clone(), Some(task.clone())));
                if !start.needs.is_empty() && start.needs == start.completed {
                    task.apply(&TaskEvent::Ready);
                    root.advance_revision()?;
                    root.labels.insert("board.task".into(), "ready".into());
                    snapshots.push((ThreadChange::Task(TaskEvent::Ready), root.clone(), Some(task.clone())));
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
                        root.labels.insert("board.task".into(), task.status().as_str().into());
                        snapshots.push((ThreadChange::Task(event), root.clone(), Some(task.clone())));
                    }
                }
            }
            _ if self.thread_id.is_none() => return Err(ThreadError::NoThread),
            ThreadAction::HandoffTask { assignee } => {
                if assignee.trim().is_empty() {
                    return Err(ThreadError::Invalid("workload assignee"));
                }
                let mut root = self.writable(&cmd.thread_id, None)?;
                let mut task = self.task.clone().unwrap_or_else(|| Task::create(BTreeSet::new()));
                if !task.bind_workload(assignee)? {
                    return Err(ThreadError::NoChange);
                }
                root.labels.insert("board.task".into(), task.status().as_str().into());
                let change = if self.task.is_none() {
                    ThreadChange::TaskAttached
                } else {
                    ThreadChange::Task(TaskEvent::Assigned {
                        assignee: Some(assignee.clone()),
                    })
                };
                snapshots.push((change, root, Some(task)));
            }
            ThreadAction::AttachTask => {
                if self.task.is_some() {
                    return Err(ThreadError::NoChange);
                }
                let mut root = self.root().ok_or(ThreadError::NoThread)?.clone();
                if root.is_deleted() {
                    return Err(ThreadError::Deleted);
                }
                let task = Task::create(BTreeSet::new());
                root.advance_revision()?;
                root.labels.insert("board.task".into(), task.status().as_str().into());
                snapshots.push((ThreadChange::TaskAttached, root, Some(task)));
            }
            ThreadAction::React { message, emoji, remove } => {
                let target = self
                    .messages
                    .get(message)
                    .filter(|target| !target.is_deleted())
                    .ok_or(ThreadError::NoMessage)?;
                let content = emoji.as_str();
                self.conversation
                    .check_reaction(message, content, &cmd.actor, *remove)?;
                let action = if *remove {
                    ConversationAction::RemoveReaction {
                        message: message.clone(),
                        content: content.into(),
                    }
                } else {
                    ConversationAction::AddReaction {
                        message: message.clone(),
                        content: content.into(),
                    }
                };
                snapshots.push((ThreadChange::Collaboration(action), target.clone(), None));
            }
            ThreadAction::Collaborate(action) => {
                if action.needs_management() && !cmd.can_write_locked {
                    return Err(ThreadError::Locked);
                }
                self.conversation.validate(self, action, &cmd.actor)?;
                let message = self.writable(action.message(&cmd.thread_id), None)?;
                snapshots.push((ThreadChange::Collaboration(action.clone()), message, None));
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
                if id.is_empty() || self.messages.contains_key(id) {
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
                    .is_some_and(|reply_to| !self.messages.contains_key(reply_to))
                {
                    return Err(ThreadError::NoMessage);
                }
                if let Some(origin) = &metadata.origin {
                    let owner_actor = cmd.actor.split_once('+').map(|(owner, _)| owner);
                    let linked = root
                        .sync_import
                        .as_ref()
                        .filter(|stored| {
                            stored.key == metadata.key
                                && root.author.split_once('+').map(|(owner, _)| owner) == owner_actor
                        })
                        .and_then(|metadata| metadata.origin.as_ref());
                    let imported = linked.is_some_and(|linked| {
                        linked.thread() == origin.thread() || linked.subthread() == Some(origin.thread())
                    }) || root.slack_origin.as_ref().is_some_and(|stored| {
                        stored.key == metadata.key.as_str()
                            && stored.origin.thread == origin.thread()
                            && root.author.split_once('+').map(|(owner, _)| owner) == owner_actor
                    });
                    let copied = owner_actor
                        .map(|owner| owner.replace("%2B", "+").replace("%25", "%"))
                        .and_then(|owner| crate::principal_id::PrincipalId::try_from(owner).ok())
                        .is_some_and(|owner| {
                            self.connector_delivery
                                .external(&owner)
                                .iter()
                                .any(|(target, external)| {
                                    target.key() == metadata.key.as_str()
                                        && (external.as_str() == origin.thread()
                                            || Some(external.as_str()) == origin.subthread())
                                })
                        });
                    if !imported && !copied {
                        return Err(ThreadError::Invalid("connector reply source"));
                    }
                    if self.messages.values().any(|message| {
                        message.sync_import.as_ref().is_some_and(|stored| {
                            stored.key == metadata.key
                                && stored.origin.as_ref().is_some_and(|stored| {
                                    stored.subthread().unwrap_or(stored.thread())
                                        == origin.subthread().unwrap_or(origin.thread())
                                        && stored.message() == origin.message()
                                })
                        }) || message.slack_origin.as_ref().is_some_and(|stored| {
                            stored.key == metadata.key.as_str()
                                && stored.origin.thread == origin.subthread().unwrap_or(origin.thread())
                                && stored.origin.message == origin.message()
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
                message.sync_import = Some(metadata);
                snapshots.push((ThreadChange::Posted, message, None));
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
                    .as_ref()
                    .ok_or(ThreadError::Invalid("Slack reply root"))?;
                if metadata.key != *key
                    || metadata.origin.channel != origin.channel
                    || metadata.origin.thread != origin.thread
                {
                    return Err(ThreadError::Invalid("Slack reply source"));
                }
                if id.is_empty() {
                    return Err(ThreadError::Invalid("message id"));
                }
                if self.messages.contains_key(id)
                    || self.messages.values().any(|message| {
                        message
                            .slack_origin
                            .as_ref()
                            .is_some_and(|metadata| metadata.key == *key && metadata.origin == *origin)
                    })
                {
                    return Err(ThreadError::MessageExists);
                }
                let mut message = new_message(id, &cmd.actor, content, &Labels::new())?;
                message.no_sync = Some(*no_sync);
                message.slack_origin = Some(SlackImportMetadata {
                    key: key.clone(),
                    origin: origin.clone(),
                });
                snapshots.push((ThreadChange::Posted, message, None));
            }
            ThreadAction::Reply {
                id,
                no_sync,
                reply_to,
                after,
                content,
                labels,
            } => {
                if id.is_empty() {
                    return Err(ThreadError::Invalid("message id"));
                }
                if self.messages.contains_key(id) {
                    return Err(ThreadError::MessageExists);
                }
                if after.as_ref().is_some_and(|id| Some(id) != self.message_order.last()) {
                    return Err(ThreadError::ReplyConflict);
                }
                if reply_to
                    .as_ref()
                    .is_some_and(|target| !self.messages.contains_key(target))
                {
                    return Err(ThreadError::NoMessage);
                }
                let mut message = new_message(id, &cmd.actor, content, labels)?;
                message.no_sync = *no_sync;
                message.reply_to.clone_from(reply_to);
                snapshots.push((ThreadChange::Posted, message, None));
            }
            ThreadAction::Edit {
                id,
                if_revision,
                content,
            } => {
                validate_content(content)?;
                let mut message = self.writable(id, *if_revision)?;
                message.replace_content(content);
                snapshots.push((ThreadChange::Edited, message, None));
            }
            ThreadAction::ConnectorLinks { id, links } => {
                let mut message = self
                    .messages
                    .get(id)
                    .filter(|message| !message.is_deleted())
                    .ok_or(ThreadError::NoMessage)?
                    .clone();
                message.links.clone_from(links);
                if let Some(metadata) = &mut message.sync_import {
                    metadata.links.clear();
                }
                snapshots.push((ThreadChange::Linked, message, None));
            }
            ThreadAction::ImportConnectorChange { .. } => return Err(ThreadError::Invalid("connector change")),
            ThreadAction::EditTaskRoot {
                id,
                if_revision,
                content,
            } => {
                if id != &cmd.thread_id {
                    return Err(ThreadError::Invalid("task root"));
                }
                let mut task = self.task.clone().ok_or(ThreadError::NoTask)?;
                validate_content(content)?;
                let mut message = self.writable(id, Some(*if_revision))?;
                message.replace_content(content);
                if let Some(hold) = task.hold_after_edit() {
                    snapshots.push((ThreadChange::Edited, message.clone(), None));
                    message.advance_revision()?;
                    message
                        .labels
                        .insert("board.task".into(), task.status().as_str().into());
                    snapshots.push((ThreadChange::Task(hold), message, Some(task)));
                } else {
                    snapshots.push((ThreadChange::Edited, message, None));
                }
            }
            ThreadAction::Delete { id, if_revision } => {
                let mut message = self.writable(id, *if_revision)?;
                message.content = None;
                message.mentions.clear();
                message.labels.clear();
                snapshots.push((ThreadChange::Deleted, message, None));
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
                    let current = message.labels.get(&change.key);
                    let matched = match &change.condition {
                        LabelCondition::Any => true,
                        LabelCondition::Absent => current.is_none(),
                        LabelCondition::Equal(value) => current == Some(value),
                    };
                    if !matched {
                        return Err(ThreadError::LabelConflict(change.key.clone()));
                    }
                    if let Some(value) = &change.value {
                        message.labels.insert(change.key.clone(), value.clone());
                    } else {
                        message.labels.remove(&change.key);
                    }
                }
                snapshots.push((ThreadChange::LabelsChanged, message, None));
            }
            ThreadAction::VercelLabels { id, changes, expected } => {
                let mut message = self.writable(id, None)?;
                for (key, value) in expected {
                    if message.labels.get(key) != value.as_ref() {
                        return Err(ThreadError::LabelConflict(key.clone()));
                    }
                }
                for (key, value) in changes {
                    validate_label(key)?;
                    match value {
                        Some(value) => {
                            message.labels.insert(key.clone(), value.clone());
                        }
                        None => {
                            message.labels.remove(key);
                        }
                    }
                }
                snapshots.push((ThreadChange::LabelsChanged, message, None));
            }
            ThreadAction::Task { .. } | ThreadAction::ClaimReady { .. } | ThreadAction::VercelTask { .. } => {
                let mut root = self.root().ok_or(ThreadError::NoThread)?.clone();
                if root.is_deleted() {
                    return Err(ThreadError::Deleted);
                }
                let mut task = self.task.clone().ok_or(ThreadError::NoTask)?;
                let (command, events, vercel) = match &cmd.action {
                    ThreadAction::Task { command, now_ms } => {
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
                    && matches!(
                        command,
                        TaskCommand::Renew { .. }
                            | TaskCommand::Release { .. }
                            | TaskCommand::Complete { .. }
                            | TaskCommand::FinishReview { .. }
                            | TaskCommand::Fail { .. }
                            | TaskCommand::Block { epoch: Some(_), .. }
                    )
                {
                    return Err(ThreadError::Task(crate::task::TaskError::StaleLease));
                }
                for event in events {
                    task.apply(&event);
                    if let Some(command) = vercel {
                        task.apply_vercel_metadata(command, &event);
                    }
                    if matches!(event, TaskEvent::Claimed { .. }) {
                        task.lease_is_workload = Some(cmd.actor_is_workload);
                    } else if !matches!(task.status(), crate::task::TaskStatus::Claimed { .. }) {
                        task.lease_is_workload = None;
                    }
                    if matches!(
                        event,
                        TaskEvent::Completed | TaskEvent::Failed { .. } | TaskEvent::Canceled
                    ) {
                        let (epoch, disposition) = match command {
                            TaskCommand::Complete { epoch } => (epoch, WorkDisposition::ExecutionCompleted),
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
                        task.completion = Some(WorkCompletion {
                            actor: cmd.actor.clone(),
                            workload: cmd.actor_is_workload,
                            epoch,
                            disposition,
                        });
                    } else {
                        task.completion = None;
                    }
                    root.advance_revision()?;
                    root.labels.insert("board.task".into(), task.status().as_str().into());
                    snapshots.push((ThreadChange::Task(event), root.clone(), Some(task.clone())));
                }
            }
        }
        let mut events: Vec<_> = snapshots
            .into_iter()
            .map(|(change, message, task)| {
                let root_labels = if message.id == cmd.thread_id {
                    message.labels.clone()
                } else {
                    self.root().map(|root| root.labels.clone()).unwrap_or_default()
                };
                ThreadEvent {
                    thread_id: cmd.thread_id.clone(),
                    channel: channel.into(),
                    actor: cmd.actor.clone(),
                    actor_profile: cmd.actor_profile.clone(),
                    sync_from: match &cmd.action {
                        ThreadAction::ImportConnectorRoot { metadata, .. }
                        | ThreadAction::ImportConnectorReply { metadata, .. } => metadata.from.clone(),
                        _ => None,
                    },
                    connector_actor: match &cmd.action {
                        ThreadAction::ImportConnectorRoot { metadata, .. }
                        | ThreadAction::ImportConnectorReply { metadata, .. } => Some(metadata.author.clone()),
                        _ => None,
                    },
                    actor_is_workload: Some(cmd.actor_is_workload),
                    change,
                    message,
                    root_labels,
                    task,
                    receipt: None,
                }
            })
            .collect();
        if let (Some(key), Some(last)) = (&cmd.idempotency_key, events.last_mut()) {
            last.receipt = Some(Receipt {
                key: key.clone(),
                actor_is_workload: matches!(cmd.action, ThreadAction::Task { .. } | ThreadAction::ClaimReady { .. })
                    .then_some(cmd.actor_is_workload),
                fingerprint,
                message_id: last.message.id.clone(),
                revision: last.message.revision,
            });
        }
        Ok(events)
    }
}

impl trogon_decider::StateSnapshot for ThreadState {
    type Payload = Self;
}

impl AsRef<Self> for ThreadState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl trogon_decider_runtime::SnapshotType for ThreadState {
    type Error = trogon_decider_runtime::InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<trogon_decider_runtime::SnapshotTypeName, Self::Error> {
        trogon_decider_runtime::SnapshotTypeName::new("board.thread.v1")
    }
}

impl trogon_decider_runtime::SnapshotPayloadEncode for ThreadState {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl trogon_decider_runtime::SnapshotPayloadDecode for ThreadState {
    type Error = serde_json::Error;

    fn decode(payload: trogon_decider_runtime::SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        serde_json::from_slice(payload.payload)
    }
}

impl Evolve<ThreadEvent> for ThreadState {
    type Error = ThreadError;

    fn evolve(mut self, event: &ThreadEvent) -> Result<Self, Self::Error> {
        if self.thread_id.is_none() {
            if event.message.id != event.thread_id
                || !matches!(event.change, ThreadChange::Posted | ThreadChange::TaskCreated)
            {
                return Err(ThreadError::Invalid("thread creation event"));
            }
            self.thread_id = Some(event.thread_id.clone());
            self.channel = Some(event.channel.clone());
        } else if self.thread_id.as_ref() != Some(&event.thread_id) || self.channel.as_ref() != Some(&event.channel) {
            return Err(ThreadError::Invalid("event stream"));
        }
        if let ThreadChange::ConnectorDelivery(delivery) = &event.change
            && (event.actor_is_workload != Some(true)
                || event.actor != delivery.owner().as_str().replace('%', "%25").replace('+', "%2B")
                || self.root().is_none_or(Message::is_deleted)
                || self
                    .messages
                    .get(&event.message.id)
                    .is_none_or(|saved| saved != &event.message || saved.is_deleted())
                || event.task.is_some()
                || event.receipt.is_some()
                || event.sync_from.is_some()
                || event.connector_actor.is_some()
                || self.root().is_none_or(|root| root.labels != event.root_labels))
        {
            return Err(ThreadError::Invalid("connector receipt event"));
        }
        let is_new = matches!(event.change, ThreadChange::Posted | ThreadChange::TaskCreated);
        match (is_new, self.messages.get(&event.message.id)) {
            (false, Some(old))
                if matches!(event.change, ThreadChange::ConnectorDelivery(_))
                    && old == &event.message
                    && !old.is_deleted() => {}
            (true, None) if event.message.revision == 1 => self.message_order.push(event.message.id.clone()),
            (false, Some(old))
                if matches!(event.change, ThreadChange::Linked) && !old.is_deleted() && {
                    let mut expected = old.clone();
                    expected.links.clone_from(&event.message.links);
                    if let Some(metadata) = &mut expected.sync_import {
                        metadata.links.clear();
                    }
                    expected == event.message
                } => {}
            (false, Some(old))
                if matches!(
                    event.change,
                    ThreadChange::Collaboration(
                        crate::conversation::ConversationAction::AddReaction { .. }
                            | crate::conversation::ConversationAction::RemoveReaction { .. }
                    )
                ) && old == &event.message
                    && !old.is_deleted() => {}
            (false, Some(old)) if old.revision.checked_add(1) == Some(event.message.revision) && !old.is_deleted() => {}
            _ => return Err(ThreadError::RevisionConflict),
        }
        match &event.change {
            ThreadChange::ConnectorDelivery(delivery) => {
                self.connector_delivery.apply(&event.message.id, delivery)?;
            }
            ThreadChange::Collaboration(action) => self.conversation.apply(action, &event.actor),
            ThreadChange::Deleted => self.conversation.forget(&event.message.id),
            _ => {}
        }
        if let Some(task) = &event.task {
            self.task = Some(task.clone());
        }
        if event.message.id == event.thread_id && event.message.is_deleted() {
            self.task = None;
        }
        self.messages.insert(event.message.id.clone(), event.message.clone());
        if let Some(receipt) = &event.receipt {
            self.receipts
                .entry(event.actor.clone())
                .or_default()
                .insert(receipt.key.clone(), receipt.clone());
        }
        Ok(self)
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
    fn decide(state: &ThreadState, command: &Self) -> Result<Decision<Self>, ThreadError> {
        let events = Events::from_vec(state.decide(command)?).ok_or(ThreadError::NoChange)?;
        Ok(Decision::events(events))
    }
}

impl trogon_decider_runtime::EventIdentity for ThreadEvent {}

impl EventType for ThreadEvent {
    type Error = std::convert::Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(self.change.kind())
    }
}

impl EventEncode for ThreadEvent {
    type Error = serde_json::Error;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

#[derive(Debug, Error)]
pub enum EventDecodeError {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("stored event type and payload differ")]
    TypeMismatch,
}

impl EventDecode for ThreadEvent {
    type Error = EventDecodeError;
    fn decode(stored: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if !matches!(
            stored.event_type,
            "conversation.locked"
                | "conversation.unlocked"
                | "comment.pinned"
                | "comment.unpinned"
                | "reaction.added"
                | "reaction.removed"
                | "message.posted"
                | "message.edited"
                | "message.linked"
                | "thread.synced"
                | "message.synced"
                | "message.files_synced"
                | "message.sync_failed"
                | "message.deleted"
                | "labels.changed"
                | "task.created"
                | "task.attached"
                | "task.ready"
                | "task.claimed"
                | "task.renewed"
                | "task.released"
                | "task.completed"
                | "task.failed"
                | "task.blocked"
                | "task.unblocked"
                | "task.canceled"
                | "task.reopened"
                | "task.assigned"
                | "task.needs_changed"
                | "task.expired"
        ) {
            return Ok(EventDecodeOutcome::Skipped);
        }
        let event: Self = serde_json::from_slice(stored.payload)?;
        if event.change.kind() != stored.event_type {
            return Err(EventDecodeError::TypeMismatch);
        }
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

#[cfg(test)]
mod tests;
