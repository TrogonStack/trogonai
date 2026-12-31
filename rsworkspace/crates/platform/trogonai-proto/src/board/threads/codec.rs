use std::collections::BTreeMap;

use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventType, InvalidSnapshotTypeNameError,
    SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType, SnapshotTypeName, StateSnapshot,
};

use super::{state_v1, v1};
use trogon_decider_codec::protobuf::snapshot_type as proto_snapshot_type;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ThreadStateSnapshotPayloadError(#[source] buffa::DecodeError);

#[derive(Debug, thiserror::Error)]
pub enum ThreadEventPayloadError {
    #[error("event carries no change")]
    MissingEvent,
    #[error("stored event type and payload differ")]
    TypeMismatch,
    #[error(transparent)]
    Decode(#[from] buffa::DecodeError),
}

impl v1::ThreadEvent {
    pub fn kind(&self) -> &'static str {
        self.change.as_option().map_or("", v1::ThreadChange::kind)
    }

    pub fn effective_labels(&self) -> v1::Labels {
        let mut labels = BTreeMap::new();
        if let Some(message) = self.message.as_option()
            && let Some(saved) = message.labels.as_option()
        {
            collect_labels(saved, &mut labels);
        }
        if let Some(saved) = self.root_labels.as_option() {
            collect_labels(saved, &mut labels);
        }
        labels_from_map(labels)
    }
}

impl v1::ThreadChange {
    pub fn kind(&self) -> &'static str {
        thread_change_kind_from_message(self).unwrap_or("")
    }
}

impl v1::TaskEvent {
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", task_event_kind)
    }
}

impl v1::Message {
    pub fn is_deleted(&self) -> bool {
        !self.content.is_set()
    }
}

impl v1::Labels {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, key: &str) -> Option<&String> {
        self.entries
            .iter()
            .find(|entry| entry.key == key)
            .map(|entry| &entry.value)
    }

    pub fn insert(&mut self, key: String, value: String) -> Option<String> {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) {
            return Some(std::mem::replace(&mut entry.value, value));
        }
        self.entries.push(v1::Label { key, value });
        self.entries.sort_by(|left, right| left.key.cmp(&right.key));
        None
    }

    pub fn remove(&mut self, key: &str) -> Option<String> {
        let index = self.entries.iter().position(|entry| entry.key == key)?;
        Some(self.entries.remove(index).value)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.entries.iter().map(|entry| (&entry.key, &entry.value))
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.iter().map(|entry| &entry.key)
    }
}

impl<const N: usize> From<[(String, String); N]> for v1::Labels {
    fn from(entries: [(String, String); N]) -> Self {
        let mut labels = Self::new();
        for (key, value) in entries {
            labels.insert(key, value);
        }
        labels
    }
}

impl v1::StringSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, value: String) -> bool {
        if self.values.contains(&value) {
            return false;
        }
        self.values.push(value);
        self.values.sort();
        true
    }

    pub fn remove(&mut self, value: &str) -> bool {
        let Some(index) = self.values.iter().position(|saved| saved == value) else {
            return false;
        };
        self.values.remove(index);
        true
    }

    pub fn contains(&self, value: &str) -> bool {
        self.values.iter().any(|saved| saved == value)
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn clear(&mut self) {
        self.values.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = &String> {
        self.values.iter()
    }
}

impl<const N: usize> From<[String; N]> for v1::StringSet {
    fn from(values: [String; N]) -> Self {
        let mut set = Self::new();
        for value in values {
            set.insert(value);
        }
        set
    }
}

impl v1::MentionedActors {
    pub fn get(&self, handle: &str) -> Option<&v1::ConnectorActor> {
        self.entries
            .iter()
            .find(|entry| entry.handle == handle)
            .and_then(|entry| entry.actor.as_option())
    }

    pub fn contains_key(&self, handle: &str) -> bool {
        self.get(handle).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &v1::ConnectorActor)> {
        self.entries
            .iter()
            .filter_map(|entry| entry.actor.as_option().map(|actor| (&entry.handle, actor)))
    }

    pub fn insert(&mut self, handle: String, actor: v1::ConnectorActor) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.handle == handle) {
            entry.actor = actor.into();
            return;
        }
        self.entries.push(v1::MentionedActor {
            handle,
            actor: actor.into(),
        });
        self.entries.sort_by(|left, right| left.handle.cmp(&right.handle));
    }

    pub fn extend(&mut self, actors: BTreeMap<String, v1::ConnectorActor>) {
        for (handle, actor) in actors {
            self.insert(handle, actor);
        }
    }
}

impl v1::ConnectorDelivery {
    pub fn kind(&self) -> &'static str {
        match self.action.as_ref() {
            Some(v1::__buffa::oneof::connector_delivery::Action::Thread(_)) => "thread.synced",
            Some(v1::__buffa::oneof::connector_delivery::Action::Message(_)) => "message.synced",
            Some(v1::__buffa::oneof::connector_delivery::Action::Files(_)) => "message.files_synced",
            Some(v1::__buffa::oneof::connector_delivery::Action::Failed(_)) => "message.sync_failed",
            None => "",
        }
    }
}

impl v1::ConversationAction {
    pub fn kind(&self) -> &'static str {
        match self.action.as_ref() {
            Some(v1::__buffa::oneof::conversation_action::Action::Lock(_)) => "conversation.locked",
            Some(v1::__buffa::oneof::conversation_action::Action::Unlock(_)) => "conversation.unlocked",
            Some(v1::__buffa::oneof::conversation_action::Action::Pin(_)) => "comment.pinned",
            Some(v1::__buffa::oneof::conversation_action::Action::Unpin(_)) => "comment.unpinned",
            Some(v1::__buffa::oneof::conversation_action::Action::AddReaction(_)) => "reaction.added",
            Some(v1::__buffa::oneof::conversation_action::Action::RemoveReaction(_)) => "reaction.removed",
            None => "",
        }
    }
}

pub const fn task_event_kind(event: &super::TaskEventCase) -> &'static str {
    match event {
        super::TaskEventCase::Ready(_) => "task.ready",
        super::TaskEventCase::Claimed(_) => "task.claimed",
        super::TaskEventCase::Renewed(_) => "task.renewed",
        super::TaskEventCase::Released(_) => "task.released",
        super::TaskEventCase::Completed(_) => "task.completed",
        super::TaskEventCase::Failed(_) => "task.failed",
        super::TaskEventCase::Blocked(_) => "task.blocked",
        super::TaskEventCase::Unblocked(_) => "task.unblocked",
        super::TaskEventCase::Canceled(_) => "task.canceled",
        super::TaskEventCase::Reopened(_) => "task.reopened",
        super::TaskEventCase::Assigned(_) => "task.assigned",
        super::TaskEventCase::NeedsChanged(_) => "task.needs_changed",
        super::TaskEventCase::DependencyChanged(change) if matches!(change.position_only, Some(true)) => {
            "task.dependency_observed"
        }
        super::TaskEventCase::DependencyChanged(_) => "task.dependency_changed",
        super::TaskEventCase::Expired(_) => "task.expired",
        super::TaskEventCase::SessionRecorded(_) => "task.session_recorded",
        super::TaskEventCase::PermissionRequested(_) => "task.permission_requested",
        super::TaskEventCase::PermissionAnswered(_) => "task.permission_answered",
        super::TaskEventCase::PermissionCleared(_) => "task.permission_cleared",
        super::TaskEventCase::LiveRunRecorded(_) => "task.live_run_recorded",
        super::TaskEventCase::LiveRunCleared(_) => "task.live_run_cleared",
    }
}

pub fn thread_change_kind(change: &super::ThreadChangeCase) -> &'static str {
    match change {
        super::ThreadChangeCase::ConnectorDelivery(change) => {
            change.delivery.as_option().map_or("", v1::ConnectorDelivery::kind)
        }
        super::ThreadChangeCase::Collaboration(change) => {
            change.action.as_option().map_or("", v1::ConversationAction::kind)
        }
        super::ThreadChangeCase::ClaimAttemptClosed(_) => "task.claim_attempt_closed",
        super::ThreadChangeCase::GraphEffectClosed(_) => "task.graph_effect_closed",
        super::ThreadChangeCase::TransferFenceAcquired(_) => "issue.thread_fenced",
        super::ThreadChangeCase::TransferFenceReleased(_) => "issue.thread_unfenced",
        super::ThreadChangeCase::TransferFenceDeclined(_) => "issue.thread_fence_declined",
        super::ThreadChangeCase::Posted(_) => "message.posted",
        super::ThreadChangeCase::Edited(_) => "message.edited",
        super::ThreadChangeCase::Linked(_) => "message.linked",
        super::ThreadChangeCase::Deleted(_) => "message.deleted",
        super::ThreadChangeCase::LabelsChanged(_) => "labels.changed",
        super::ThreadChangeCase::TaskCreated(_) => "task.created",
        super::ThreadChangeCase::TaskAttached(_) => "task.attached",
        super::ThreadChangeCase::Task(change) => change.event.as_option().map_or("", v1::TaskEvent::kind),
        super::ThreadChangeCase::AttachmentLinked(_) => "attachment.linked",
        super::ThreadChangeCase::AttachmentUnavailable(_) => "attachment.unavailable",
        super::ThreadChangeCase::AttachmentRetried(_) => "attachment.retried",
    }
}

impl EventEncode for v1::ThreadEvent {
    type Error = ThreadEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event_type()?;
        match self.change.change.as_ref() {
            Some(super::ThreadChangeCase::TransferFenceAcquired(fence)) => Ok(fence.encode_to_vec()),
            Some(super::ThreadChangeCase::TransferFenceReleased(fence)) => Ok(fence.encode_to_vec()),
            Some(super::ThreadChangeCase::TransferFenceDeclined(fence)) => Ok(fence.encode_to_vec()),
            _ => Ok(self.encode_to_vec()),
        }
    }
}

impl EventDecode for v1::ThreadEvent {
    type Error = ThreadEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if !is_known_event_type(event.event_type) {
            return Ok(EventDecodeOutcome::Skipped);
        }
        let fence = match event.event_type {
            <v1::TransferFenceAcquired as buffa::MessageName>::FULL_NAME => {
                Some(v1::TransferFenceAcquired::decode_from_slice(event.payload)?.into())
            }
            <v1::TransferFenceReleased as buffa::MessageName>::FULL_NAME => {
                Some(v1::TransferFenceReleased::decode_from_slice(event.payload)?.into())
            }
            <v1::TransferFenceDeclined as buffa::MessageName>::FULL_NAME => {
                Some(v1::TransferFenceDeclined::decode_from_slice(event.payload)?.into())
            }
            _ => None,
        };
        if let Some(change) = fence {
            return Ok(EventDecodeOutcome::Decoded(v1::ThreadEvent {
                change: v1::ThreadChange { change: Some(change) }.into(),
                ..Default::default()
            }));
        }
        let decoded = v1::ThreadEvent::decode_from_slice(event.payload)?;
        if decoded.event_type()? != event.event_type {
            return Err(ThreadEventPayloadError::TypeMismatch);
        }
        Ok(EventDecodeOutcome::Decoded(decoded))
    }
}

impl EventType for v1::ThreadEvent {
    type Error = ThreadEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        let change = self.change.as_option().ok_or(ThreadEventPayloadError::MissingEvent)?;
        thread_event_type(change).ok_or(ThreadEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::ThreadEvent {}

impl StateSnapshot for state_v1::ThreadStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::ThreadStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::ThreadStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::ThreadStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::ThreadStateSnapshot {
    type Error = ThreadStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(ThreadStateSnapshotPayloadError)
    }
}

fn thread_event_type(change: &v1::ThreadChange) -> Option<&'static str> {
    match change.change.as_ref()? {
        super::ThreadChangeCase::ConnectorDelivery(change) => {
            change.delivery.as_option().and_then(connector_delivery_event_type)
        }
        super::ThreadChangeCase::Collaboration(change) => change.action.as_option().and_then(conversation_event_type),
        super::ThreadChangeCase::ClaimAttemptClosed(_) => Some(event_type::<v1::ClaimAttemptClosed>()),
        super::ThreadChangeCase::GraphEffectClosed(_) => Some(event_type::<v1::GraphEffectClosed>()),
        super::ThreadChangeCase::TransferFenceAcquired(_) => Some(event_type::<v1::TransferFenceAcquired>()),
        super::ThreadChangeCase::TransferFenceReleased(_) => Some(event_type::<v1::TransferFenceReleased>()),
        super::ThreadChangeCase::TransferFenceDeclined(_) => Some(event_type::<v1::TransferFenceDeclined>()),
        super::ThreadChangeCase::Posted(_) => Some(event_type::<v1::PostedChange>()),
        super::ThreadChangeCase::Edited(_) => Some(event_type::<v1::EditedChange>()),
        super::ThreadChangeCase::Linked(_) => Some(event_type::<v1::LinkedChange>()),
        super::ThreadChangeCase::Deleted(_) => Some(event_type::<v1::DeletedChange>()),
        super::ThreadChangeCase::LabelsChanged(_) => Some(event_type::<v1::LabelsChangedChange>()),
        super::ThreadChangeCase::TaskCreated(_) => Some(event_type::<v1::TaskCreatedChange>()),
        super::ThreadChangeCase::TaskAttached(_) => Some(event_type::<v1::TaskAttachedChange>()),
        super::ThreadChangeCase::Task(change) => change.event.as_option().and_then(task_event_type),
        super::ThreadChangeCase::AttachmentLinked(_) => Some(event_type::<v1::AttachmentLinked>()),
        super::ThreadChangeCase::AttachmentUnavailable(_) => Some(event_type::<v1::AttachmentUnavailable>()),
        super::ThreadChangeCase::AttachmentRetried(_) => Some(event_type::<v1::AttachmentRetried>()),
    }
}

fn connector_delivery_event_type(delivery: &v1::ConnectorDelivery) -> Option<&'static str> {
    match delivery.action.as_ref()? {
        v1::__buffa::oneof::connector_delivery::Action::Thread(_) => Some(event_type::<v1::ConnectorThreadDelivery>()),
        v1::__buffa::oneof::connector_delivery::Action::Message(_) => {
            Some(event_type::<v1::ConnectorMessageDelivery>())
        }
        v1::__buffa::oneof::connector_delivery::Action::Files(_) => Some(event_type::<v1::ConnectorFilesDelivery>()),
        v1::__buffa::oneof::connector_delivery::Action::Failed(_) => Some(event_type::<v1::ConnectorFailedDelivery>()),
    }
}

fn conversation_event_type(action: &v1::ConversationAction) -> Option<&'static str> {
    match action.action.as_ref()? {
        v1::__buffa::oneof::conversation_action::Action::Lock(_) => Some(event_type::<v1::ConversationLock>()),
        v1::__buffa::oneof::conversation_action::Action::Unlock(_) => Some(event_type::<v1::ConversationUnlock>()),
        v1::__buffa::oneof::conversation_action::Action::Pin(_) => Some(event_type::<v1::ConversationPin>()),
        v1::__buffa::oneof::conversation_action::Action::Unpin(_) => Some(event_type::<v1::ConversationUnpin>()),
        v1::__buffa::oneof::conversation_action::Action::AddReaction(_) => {
            Some(event_type::<v1::ConversationAddReaction>())
        }
        v1::__buffa::oneof::conversation_action::Action::RemoveReaction(_) => {
            Some(event_type::<v1::ConversationRemoveReaction>())
        }
    }
}

fn task_event_type(event: &v1::TaskEvent) -> Option<&'static str> {
    match event.event.as_ref()? {
        super::TaskEventCase::Ready(_) => Some(event_type::<v1::TaskReadyEvent>()),
        super::TaskEventCase::Claimed(_) => Some(event_type::<v1::TaskClaimedEvent>()),
        super::TaskEventCase::Renewed(_) => Some(event_type::<v1::TaskRenewedEvent>()),
        super::TaskEventCase::Released(_) => Some(event_type::<v1::TaskReleasedEvent>()),
        super::TaskEventCase::Completed(_) => Some(event_type::<v1::TaskCompletedEvent>()),
        super::TaskEventCase::Failed(_) => Some(event_type::<v1::TaskFailedEvent>()),
        super::TaskEventCase::Blocked(_) => Some(event_type::<v1::TaskBlockedEvent>()),
        super::TaskEventCase::Unblocked(_) => Some(event_type::<v1::TaskUnblockedEvent>()),
        super::TaskEventCase::Canceled(_) => Some(event_type::<v1::TaskCanceledEvent>()),
        super::TaskEventCase::Reopened(_) => Some(event_type::<v1::TaskReopenedEvent>()),
        super::TaskEventCase::Assigned(_) => Some(event_type::<v1::TaskAssignedEvent>()),
        super::TaskEventCase::NeedsChanged(_) => Some(event_type::<v1::TaskNeedsChangedEvent>()),
        super::TaskEventCase::DependencyChanged(_) => Some(event_type::<v1::TaskDependencyChangedEvent>()),
        super::TaskEventCase::Expired(_) => Some(event_type::<v1::TaskExpiredEvent>()),
        super::TaskEventCase::SessionRecorded(_) => Some(event_type::<v1::TaskSessionRecordedEvent>()),
        super::TaskEventCase::PermissionRequested(_) => Some(event_type::<v1::TaskPermissionRequestedEvent>()),
        super::TaskEventCase::PermissionAnswered(_) => Some(event_type::<v1::TaskPermissionAnsweredEvent>()),
        super::TaskEventCase::PermissionCleared(_) => Some(event_type::<v1::TaskPermissionClearedEvent>()),
        super::TaskEventCase::LiveRunRecorded(_) => Some(event_type::<v1::TaskLiveRunRecordedEvent>()),
        super::TaskEventCase::LiveRunCleared(_) => Some(event_type::<v1::TaskLiveRunClearedEvent>()),
    }
}

fn is_known_event_type(event_type: &str) -> bool {
    matches!(
        event_type,
        <v1::ConnectorThreadDelivery as buffa::MessageName>::FULL_NAME
            | <v1::ConnectorMessageDelivery as buffa::MessageName>::FULL_NAME
            | <v1::ConnectorFilesDelivery as buffa::MessageName>::FULL_NAME
            | <v1::ConnectorFailedDelivery as buffa::MessageName>::FULL_NAME
            | <v1::ConversationLock as buffa::MessageName>::FULL_NAME
            | <v1::ConversationUnlock as buffa::MessageName>::FULL_NAME
            | <v1::ConversationPin as buffa::MessageName>::FULL_NAME
            | <v1::ConversationUnpin as buffa::MessageName>::FULL_NAME
            | <v1::ConversationAddReaction as buffa::MessageName>::FULL_NAME
            | <v1::ConversationRemoveReaction as buffa::MessageName>::FULL_NAME
            | <v1::ClaimAttemptClosed as buffa::MessageName>::FULL_NAME
            | <v1::GraphEffectClosed as buffa::MessageName>::FULL_NAME
            | <v1::TransferFenceAcquired as buffa::MessageName>::FULL_NAME
            | <v1::TransferFenceReleased as buffa::MessageName>::FULL_NAME
            | <v1::TransferFenceDeclined as buffa::MessageName>::FULL_NAME
            | <v1::PostedChange as buffa::MessageName>::FULL_NAME
            | <v1::EditedChange as buffa::MessageName>::FULL_NAME
            | <v1::LinkedChange as buffa::MessageName>::FULL_NAME
            | <v1::DeletedChange as buffa::MessageName>::FULL_NAME
            | <v1::LabelsChangedChange as buffa::MessageName>::FULL_NAME
            | <v1::TaskCreatedChange as buffa::MessageName>::FULL_NAME
            | <v1::TaskAttachedChange as buffa::MessageName>::FULL_NAME
            | <v1::AttachmentLinked as buffa::MessageName>::FULL_NAME
            | <v1::AttachmentUnavailable as buffa::MessageName>::FULL_NAME
            | <v1::AttachmentRetried as buffa::MessageName>::FULL_NAME
            | <v1::TaskReadyEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskClaimedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskRenewedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskReleasedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskCompletedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskFailedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskBlockedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskUnblockedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskCanceledEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskReopenedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskAssignedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskNeedsChangedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskDependencyChangedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskExpiredEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskSessionRecordedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskPermissionRequestedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskPermissionAnsweredEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskPermissionClearedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskLiveRunRecordedEvent as buffa::MessageName>::FULL_NAME
            | <v1::TaskLiveRunClearedEvent as buffa::MessageName>::FULL_NAME
    )
}

fn thread_change_kind_from_message(change: &v1::ThreadChange) -> Option<&'static str> {
    change.change.as_ref().map(thread_change_kind)
}

fn event_type<Payload: buffa::MessageName>() -> &'static str {
    Payload::FULL_NAME
}

fn collect_labels(labels: &v1::Labels, into: &mut BTreeMap<String, String>) {
    for label in &labels.entries {
        into.insert(label.key.clone(), label.value.clone());
    }
}

fn labels_from_map(labels: BTreeMap<String, String>) -> v1::Labels {
    v1::Labels {
        entries: labels
            .into_iter()
            .map(|(key, value)| v1::Label { key, value })
            .collect(),
    }
}

macro_rules! impl_eq {
    ($($ty:ty),* $(,)?) => {
        $(impl Eq for $ty {})*
    };
}

impl_eq!(
    v1::Empty,
    v1::Labels,
    v1::Label,
    v1::StringSet,
    v1::MentionedActors,
    v1::MentionedActor,
    v1::Block,
    v1::Attachment,
    v1::UploadedSource,
    v1::ProviderSource,
    v1::Content,
    v1::SlackImportOrigin,
    v1::SlackImportMetadata,
    v1::ActorProfile,
    v1::ConnectorActor,
    v1::ConnectorKey,
    v1::ConnectorLinkFile,
    v1::ConnectorLinkSnapshot,
    v1::ConnectorLink,
    v1::ConnectorOrigin,
    v1::ConnectorImportMetadata,
    v1::ConnectorTarget,
    v1::ConnectorCopy,
    v1::ConnectorFiles,
    v1::ConnectorThreadDelivery,
    v1::ConnectorMessageDelivery,
    v1::ConnectorFilesDelivery,
    v1::ConnectorFailedDelivery,
    v1::ConnectorDelivery,
    v1::ConnectorTargetState,
    v1::ConnectorTargetStateEntry,
    v1::ConnectorExternalEntry,
    v1::ConnectorMessageReceipt,
    v1::ConnectorCopyState,
    v1::ConnectorCopyStateEntry,
    v1::ConnectorMessageCopies,
    v1::ConnectorOwnerDeliveryState,
    v1::ConnectorDeliveryState,
    v1::ConversationLock,
    v1::ConversationUnlock,
    v1::ConversationPin,
    v1::ConversationUnpin,
    v1::ConversationAddReaction,
    v1::ConversationRemoveReaction,
    v1::ConversationAction,
    v1::ReactionEntry,
    v1::MessageReactions,
    v1::Conversation,
    v1::Message,
    v1::Lease,
    v1::TaskStatusCreated,
    v1::TaskStatusReady,
    v1::TaskStatusClaimed,
    v1::TaskStatusBlocked,
    v1::TaskStatusCompleted,
    v1::TaskStatusFailed,
    v1::TaskStatusCanceled,
    v1::TaskStatus,
    v1::WorkCompletion,
    v1::Task,
    v1::Receipt,
    v1::ThreadEvent,
    v1::ConnectorDeliveryChange,
    v1::CollaborationChange,
    v1::ClaimAttemptClosed,
    v1::GraphEffectClosed,
    v1::PostedChange,
    v1::EditedChange,
    v1::LinkedChange,
    v1::DeletedChange,
    v1::LabelsChangedChange,
    v1::TaskCreatedChange,
    v1::TaskAttachedChange,
    v1::TaskChange,
    v1::ThreadChange,
    v1::TaskReadyEvent,
    v1::TaskClaimedEvent,
    v1::TaskRenewedEvent,
    v1::TaskReleasedEvent,
    v1::TaskCompletedEvent,
    v1::TaskFailedEvent,
    v1::TaskBlockedEvent,
    v1::TaskUnblockedEvent,
    v1::TaskCanceledEvent,
    v1::TaskReopenedEvent,
    v1::TaskAssignedEvent,
    v1::TaskNeedsChangedEvent,
    v1::TaskDependencyChangedEvent,
    v1::TaskExpiredEvent,
    v1::TaskSessionRecordedEvent,
    v1::TaskEvent,
    state_v1::ThreadStateSnapshot,
    state_v1::MessageEntry,
    state_v1::ActorReceipts,
    state_v1::ReceiptEntry,
);

#[cfg(test)]
mod tests;
