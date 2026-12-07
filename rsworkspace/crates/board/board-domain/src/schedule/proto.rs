use std::convert::Infallible;

use buffa::{EnumValue, MessageField, MessageName};
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, StateSnapshot};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_proto::board::{
    schedules::{
        ScheduleEventPayloadError, state_v1, v1,
        v1::__buffa::oneof::{
            schedule_event::Event as ScheduleEventCase, schedule_status::State as ScheduleStateCase,
            schedule_target::Target as ScheduleTargetCase,
        },
    },
    v1 as board_v1,
    v1::__buffa::oneof::{channel_pattern::Kind as ChannelPatternKind, principal::Kind as PrincipalKind},
};

use super::{
    ActorProfile, ScheduleCancellation, ScheduleCancellationReason, ScheduleEvent, ScheduleSpec, ScheduleState,
    ScheduleStatus, ScheduleTarget, ScheduleView, VercelSchedule,
};
use crate::{
    board::{ChannelPath, ChannelPattern, GrantScope, Permission, Permissions, Principal, PrincipalId},
    thread::{Attachment, Block, Content, Labels},
    watcher::Owner,
};

#[derive(Debug, thiserror::Error)]
pub enum ScheduleProtoError {
    #[error("missing {0}")]
    Missing(&'static str),
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("unknown {0} enum value {1}")]
    UnknownEnum(&'static str, i32),
    #[error("invalid block JSON: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum ScheduleEventDecodeError {
    #[error(transparent)]
    Payload(#[from] ScheduleEventPayloadError),
    #[error(transparent)]
    Proto(#[from] ScheduleProtoError),
}

#[derive(Debug, thiserror::Error)]
pub enum ScheduleSnapshotDecodeError {
    #[error(transparent)]
    Payload(#[from] trogonai_proto::board::schedules::ScheduleStateSnapshotPayloadError),
    #[error(transparent)]
    Proto(#[from] ScheduleProtoError),
}

fn required<'a, T>(value: Option<&'a T>, field: &'static str) -> Result<&'a T, ScheduleProtoError> {
    value.ok_or(ScheduleProtoError::Missing(field))
}

fn nonzero_u64(value: Option<u64>, field: &'static str) -> Result<Option<std::num::NonZeroU64>, ScheduleProtoError> {
    value
        .map(|value| std::num::NonZeroU64::new(value).ok_or(ScheduleProtoError::Invalid(field)))
        .transpose()
}

fn nonzero_u32(value: Option<u32>, field: &'static str) -> Result<Option<std::num::NonZeroU32>, ScheduleProtoError> {
    value
        .map(|value| std::num::NonZeroU32::new(value).ok_or(ScheduleProtoError::Invalid(field)))
        .transpose()
}

fn channel_to_proto(value: &ChannelPath) -> board_v1::ChannelPath {
    board_v1::ChannelPath {
        value: value.as_str().to_owned(),
    }
}

fn channel_from_proto(value: &board_v1::ChannelPath) -> Result<ChannelPath, ScheduleProtoError> {
    ChannelPath::try_from(value.value.clone()).map_err(|_| ScheduleProtoError::Invalid("channel path"))
}

fn principal_id_to_proto(value: &PrincipalId) -> board_v1::PrincipalId {
    board_v1::PrincipalId {
        value: value.as_str().to_owned(),
    }
}

fn principal_id_from_proto(value: &board_v1::PrincipalId) -> Result<PrincipalId, ScheduleProtoError> {
    PrincipalId::try_from(value.value.clone()).map_err(|_| ScheduleProtoError::Invalid("principal id"))
}

fn principal_to_proto(value: &Principal) -> board_v1::Principal {
    let kind = match value {
        Principal::Person(id) => PrincipalKind::Person(Box::new(principal_id_to_proto(id))),
        Principal::Workload(id) => PrincipalKind::Workload(Box::new(principal_id_to_proto(id))),
    };
    board_v1::Principal { kind: Some(kind) }
}

fn principal_from_proto(value: &board_v1::Principal) -> Result<Principal, ScheduleProtoError> {
    match required(value.kind.as_ref(), "principal")? {
        PrincipalKind::Person(id) => Ok(Principal::Person(principal_id_from_proto(id)?)),
        PrincipalKind::Workload(id) => Ok(Principal::Workload(principal_id_from_proto(id)?)),
    }
}

fn permission_to_proto(value: Permission) -> board_v1::Permission {
    match value {
        Permission::Read => board_v1::Permission::Read,
        Permission::Post => board_v1::Permission::Post,
        Permission::Label => board_v1::Permission::Label,
        Permission::Manage => board_v1::Permission::Manage,
        Permission::React => board_v1::Permission::React,
    }
}

fn permission_from_proto(value: &EnumValue<board_v1::Permission>) -> Result<Permission, ScheduleProtoError> {
    match value.as_known() {
        Some(board_v1::Permission::Read) => Ok(Permission::Read),
        Some(board_v1::Permission::Post) => Ok(Permission::Post),
        Some(board_v1::Permission::Label) => Ok(Permission::Label),
        Some(board_v1::Permission::Manage) => Ok(Permission::Manage),
        Some(board_v1::Permission::React) => Ok(Permission::React),
        _ => Err(ScheduleProtoError::UnknownEnum("permission", value.to_i32())),
    }
}

fn permissions_to_proto(value: &Permissions) -> board_v1::Permissions {
    board_v1::Permissions {
        permissions: value.iter().copied().map(|p| permission_to_proto(p).into()).collect(),
    }
}

fn permissions_from_proto(value: &board_v1::Permissions) -> Result<Permissions, ScheduleProtoError> {
    value.permissions.iter().map(permission_from_proto).collect()
}

fn pattern_to_proto(value: &ChannelPattern) -> board_v1::ChannelPattern {
    let kind = match value {
        ChannelPattern::Everywhere => ChannelPatternKind::Everywhere(Box::default()),
        ChannelPattern::Subtree(path) => ChannelPatternKind::Subtree(Box::new(channel_to_proto(path))),
        ChannelPattern::Exact(path) => ChannelPatternKind::Exact(Box::new(channel_to_proto(path))),
    };
    board_v1::ChannelPattern { kind: Some(kind) }
}

fn pattern_from_proto(value: &board_v1::ChannelPattern) -> Result<ChannelPattern, ScheduleProtoError> {
    match required(value.kind.as_ref(), "channel pattern")? {
        ChannelPatternKind::Everywhere(_) => Ok(ChannelPattern::Everywhere),
        ChannelPatternKind::Subtree(path) => Ok(ChannelPattern::Subtree(channel_from_proto(path)?)),
        ChannelPatternKind::Exact(path) => Ok(ChannelPattern::Exact(channel_from_proto(path)?)),
    }
}

fn scope_to_proto(value: &GrantScope) -> v1::GrantScope {
    v1::GrantScope {
        entries: value
            .iter()
            .map(|(pattern, permissions)| v1::GrantScopeEntry {
                pattern: MessageField::some(pattern_to_proto(pattern)),
                permissions: MessageField::some(permissions_to_proto(permissions)),
            })
            .collect(),
    }
}

fn scope_from_proto(value: &v1::GrantScope) -> Result<GrantScope, ScheduleProtoError> {
    value
        .entries
        .iter()
        .map(|entry| {
            let pattern = pattern_from_proto(required(entry.pattern.as_option(), "grant scope pattern")?)?;
            let permissions =
                permissions_from_proto(required(entry.permissions.as_option(), "grant scope permissions")?)?;
            Ok((pattern, permissions))
        })
        .collect()
}

fn owner_to_proto(value: &Owner) -> board_v1::Owner {
    board_v1::Owner {
        principal: MessageField::some(principal_to_proto(&value.principal)),
        github: value
            .github
            .as_deref()
            .map(|github| {
                MessageField::some(board_v1::GithubIdentity {
                    repository: github.repository.clone(),
                    repository_id: github.repository_id.clone(),
                    workflow_ref: github.workflow_ref.clone(),
                    git_ref: github.git_ref.clone(),
                    event: github.event.clone(),
                })
            })
            .unwrap_or_default(),
        profile: value.profile.clone(),
        delegated_cap: value
            .delegated_cap
            .as_ref()
            .map(|permissions| MessageField::some(permissions_to_proto(permissions)))
            .unwrap_or_default(),
        delegated_until: value.delegated_until,
    }
}

fn owner_from_proto(value: &board_v1::Owner) -> Result<Owner, ScheduleProtoError> {
    Ok(Owner {
        principal: principal_from_proto(required(value.principal.as_option(), "owner principal")?)?,
        github: value.github.as_option().map(|github| {
            Box::new(crate::github_identity::GithubIdentity {
                repository: github.repository.clone(),
                repository_id: github.repository_id.clone(),
                workflow_ref: github.workflow_ref.clone(),
                git_ref: github.git_ref.clone(),
                event: github.event.clone(),
            })
        }),
        profile: value.profile.clone(),
        delegated_cap: value
            .delegated_cap
            .as_option()
            .map(permissions_from_proto)
            .transpose()?,
        delegated_until: value.delegated_until,
    })
}

fn actor_profile_to_proto(value: &ActorProfile) -> v1::ActorProfile {
    v1::ActorProfile {
        name: value.name.clone(),
        avatar: value.avatar.clone(),
        workflow_repository: value.workflow_repository.clone(),
        workflow_repository_id: value.workflow_repository_id.clone(),
    }
}

fn actor_profile_from_proto(value: &v1::ActorProfile) -> ActorProfile {
    ActorProfile {
        name: value.name.clone(),
        avatar: value.avatar.clone(),
        workflow_repository: value.workflow_repository.clone(),
        workflow_repository_id: value.workflow_repository_id.clone(),
    }
}

fn content_to_proto(value: &Content) -> v1::ScheduleContent {
    v1::ScheduleContent {
        markdown: value.markdown.clone(),
        blocks: value
            .blocks
            .iter()
            .map(|block| v1::ScheduleBlock {
                schema: block.schema.clone(),
                data: block.data.to_string(),
            })
            .collect(),
        attachments: value
            .attachments
            .iter()
            .map(|attachment| v1::ScheduleAttachment {
                id: attachment.id.clone(),
                name: attachment.name.clone(),
                content_type: attachment.content_type.clone(),
                size: attachment.size as u64,
            })
            .collect(),
    }
}

fn content_from_proto(value: &v1::ScheduleContent) -> Result<Content, ScheduleProtoError> {
    Ok(Content {
        markdown: value.markdown.clone(),
        blocks: value
            .blocks
            .iter()
            .map(|block| {
                Ok(Block {
                    schema: block.schema.clone(),
                    data: serde_json::from_str(&block.data)?,
                })
            })
            .collect::<Result<Vec<_>, ScheduleProtoError>>()?,
        attachments: value
            .attachments
            .iter()
            .map(|attachment| {
                Ok(Attachment {
                    id: attachment.id.clone(),
                    name: attachment.name.clone(),
                    content_type: attachment.content_type.clone(),
                    size: usize::try_from(attachment.size)
                        .map_err(|_| ScheduleProtoError::Invalid("attachment size"))?,
                })
            })
            .collect::<Result<Vec<_>, ScheduleProtoError>>()?,
    })
}

fn labels_to_proto(value: &Labels) -> Vec<v1::ScheduleLabel> {
    value
        .iter()
        .map(|(key, value)| v1::ScheduleLabel {
            key: key.clone(),
            value: value.clone(),
        })
        .collect()
}

fn labels_from_proto(value: &[v1::ScheduleLabel]) -> Labels {
    value
        .iter()
        .map(|label| (label.key.clone(), label.value.clone()))
        .collect()
}

fn target_to_proto(value: &ScheduleTarget) -> v1::ScheduleTarget {
    let target = match value {
        ScheduleTarget::Post { channel } => ScheduleTargetCase::Post(Box::new(v1::schedule_target::Post {
            channel: MessageField::some(channel_to_proto(channel)),
        })),
        ScheduleTarget::Reply { thread } => {
            ScheduleTargetCase::Reply(Box::new(v1::schedule_target::Reply { thread: thread.clone() }))
        }
    };
    v1::ScheduleTarget { target: Some(target) }
}

fn target_from_proto(value: &v1::ScheduleTarget) -> Result<ScheduleTarget, ScheduleProtoError> {
    match required(value.target.as_ref(), "schedule target")? {
        ScheduleTargetCase::Post(post) => Ok(ScheduleTarget::Post {
            channel: channel_from_proto(required(post.channel.as_option(), "post channel")?)?,
        }),
        ScheduleTargetCase::Reply(reply) => Ok(ScheduleTarget::Reply {
            thread: reply.thread.clone(),
        }),
    }
}

fn spec_to_proto(value: &ScheduleSpec) -> v1::ScheduleSpec {
    v1::ScheduleSpec {
        first_at_ms: value.first_at_ms,
        every_ms: value.every_ms.map(|every| every.get()),
        times: value.times.map(|times| times.get()),
        until_ms: value.until_ms,
        target: MessageField::some(target_to_proto(&value.target)),
        content: MessageField::some(content_to_proto(&value.content)),
        labels: labels_to_proto(&value.labels),
    }
}

fn spec_from_proto(value: &v1::ScheduleSpec) -> Result<ScheduleSpec, ScheduleProtoError> {
    let spec = ScheduleSpec {
        first_at_ms: value.first_at_ms,
        every_ms: nonzero_u64(value.every_ms, "every_ms")?,
        times: nonzero_u32(value.times, "times")?,
        until_ms: value.until_ms,
        target: target_from_proto(required(value.target.as_option(), "schedule target")?)?,
        content: content_from_proto(required(value.content.as_option(), "schedule content")?)?,
        labels: labels_from_proto(&value.labels),
    };
    spec.validate()
        .map_err(|_| ScheduleProtoError::Invalid("schedule timing"))?;
    Ok(spec)
}

fn status_to_proto(value: &ScheduleStatus) -> v1::ScheduleStatus {
    let state = match value {
        ScheduleStatus::Pending { due_at_ms } => {
            ScheduleStateCase::Pending(Box::new(v1::schedule_status::Pending { due_at_ms: *due_at_ms }))
        }
        ScheduleStatus::Delivering { due_at_ms } => {
            ScheduleStateCase::Delivering(Box::new(v1::schedule_status::Delivering { due_at_ms: *due_at_ms }))
        }
        ScheduleStatus::Finished => ScheduleStateCase::Finished(Box::default()),
        ScheduleStatus::Canceled => ScheduleStateCase::Canceled(Box::default()),
        ScheduleStatus::AccessRevoked => ScheduleStateCase::AccessRevoked(Box::default()),
    };
    v1::ScheduleStatus { state: Some(state) }
}

fn status_from_proto(value: &v1::ScheduleStatus) -> Result<ScheduleStatus, ScheduleProtoError> {
    match required(value.state.as_ref(), "schedule status")? {
        ScheduleStateCase::Pending(pending) => Ok(ScheduleStatus::Pending {
            due_at_ms: pending.due_at_ms,
        }),
        ScheduleStateCase::Delivering(delivering) => Ok(ScheduleStatus::Delivering {
            due_at_ms: delivering.due_at_ms,
        }),
        ScheduleStateCase::Finished(_) => Ok(ScheduleStatus::Finished),
        ScheduleStateCase::Canceled(_) => Ok(ScheduleStatus::Canceled),
        ScheduleStateCase::AccessRevoked(_) => Ok(ScheduleStatus::AccessRevoked),
    }
}

fn vercel_to_proto(value: &VercelSchedule) -> v1::VercelSchedule {
    v1::VercelSchedule {
        no_sync: value.no_sync,
        author_profile: value
            .author_profile
            .as_ref()
            .map(|profile| MessageField::some(actor_profile_to_proto(profile)))
            .unwrap_or_default(),
        scope: value
            .scope
            .as_ref()
            .map(|scope| MessageField::some(scope_to_proto(scope)))
            .unwrap_or_default(),
    }
}

fn vercel_from_proto(value: &v1::VercelSchedule) -> Result<VercelSchedule, ScheduleProtoError> {
    Ok(VercelSchedule {
        no_sync: value.no_sync,
        author_profile: value.author_profile.as_option().map(actor_profile_from_proto),
        scope: value.scope.as_option().map(scope_from_proto).transpose()?,
    })
}

fn cancellation_reason_to_proto(value: ScheduleCancellationReason) -> v1::ScheduleCancellationReason {
    match value {
        ScheduleCancellationReason::Canceled => v1::ScheduleCancellationReason::SCHEDULE_CANCELLATION_REASON_CANCELED,
        ScheduleCancellationReason::ThreadDeleted => {
            v1::ScheduleCancellationReason::SCHEDULE_CANCELLATION_REASON_THREAD_DELETED
        }
    }
}

fn cancellation_reason_from_proto(
    value: &EnumValue<v1::ScheduleCancellationReason>,
) -> Result<ScheduleCancellationReason, ScheduleProtoError> {
    match value.as_known() {
        Some(v1::ScheduleCancellationReason::SCHEDULE_CANCELLATION_REASON_CANCELED) => {
            Ok(ScheduleCancellationReason::Canceled)
        }
        Some(v1::ScheduleCancellationReason::SCHEDULE_CANCELLATION_REASON_THREAD_DELETED) => {
            Ok(ScheduleCancellationReason::ThreadDeleted)
        }
        _ => Err(ScheduleProtoError::UnknownEnum("cancellation reason", value.to_i32())),
    }
}

fn cancellation_to_proto(value: &ScheduleCancellation) -> v1::ScheduleCancellation {
    v1::ScheduleCancellation {
        actor: value.actor.clone(),
        principal: value
            .principal
            .as_ref()
            .map(|principal| MessageField::some(principal_to_proto(principal)))
            .unwrap_or_default(),
        workflow_repository_id: value.workflow_repository_id.clone(),
        reason: cancellation_reason_to_proto(value.reason).into(),
    }
}

fn cancellation_from_proto(value: &v1::ScheduleCancellation) -> Result<ScheduleCancellation, ScheduleProtoError> {
    Ok(ScheduleCancellation {
        actor: value.actor.clone(),
        principal: value.principal.as_option().map(principal_from_proto).transpose()?,
        workflow_repository_id: value.workflow_repository_id.clone(),
        reason: cancellation_reason_from_proto(&value.reason)?,
    })
}

fn view_to_proto(value: &ScheduleView) -> v1::ScheduleView {
    v1::ScheduleView {
        id: value.id.clone(),
        channel: MessageField::some(channel_to_proto(&value.channel)),
        owner: MessageField::some(owner_to_proto(&value.owner)),
        spec: MessageField::some(spec_to_proto(&value.spec)),
        delivered: value.delivered,
        last_message: value.last_message.clone(),
        vercel: value
            .vercel
            .as_ref()
            .map(|vercel| MessageField::some(vercel_to_proto(vercel)))
            .unwrap_or_default(),
        cancellation: value
            .cancellation
            .as_ref()
            .map(|cancellation| MessageField::some(cancellation_to_proto(cancellation)))
            .unwrap_or_default(),
        status: MessageField::some(status_to_proto(&value.status)),
    }
}

fn view_from_proto(value: &v1::ScheduleView) -> Result<ScheduleView, ScheduleProtoError> {
    Ok(ScheduleView {
        id: value.id.clone(),
        channel: channel_from_proto(required(value.channel.as_option(), "schedule channel")?)?,
        owner: owner_from_proto(required(value.owner.as_option(), "schedule owner")?)?,
        spec: spec_from_proto(required(value.spec.as_option(), "schedule spec")?)?,
        delivered: value.delivered,
        last_message: value.last_message.clone(),
        vercel: value.vercel.as_option().map(vercel_from_proto).transpose()?,
        cancellation: value
            .cancellation
            .as_option()
            .map(cancellation_from_proto)
            .transpose()?,
        status: status_from_proto(required(value.status.as_option(), "schedule status")?)?,
    })
}

pub(super) fn to_proto_event(value: &ScheduleEvent) -> v1::ScheduleEvent {
    let event = match value {
        ScheduleEvent::Created {
            id,
            channel,
            owner,
            spec,
            vercel,
        } => ScheduleEventCase::Created(Box::new(v1::Created {
            id: id.clone(),
            channel: MessageField::some(channel_to_proto(channel)),
            owner: MessageField::some(owner_to_proto(owner)),
            spec: MessageField::some(spec_to_proto(spec)),
            vercel: vercel
                .as_deref()
                .map(|vercel| MessageField::some(vercel_to_proto(vercel)))
                .unwrap_or_default(),
        })),
        ScheduleEvent::Started { due_at_ms } => {
            ScheduleEventCase::Started(Box::new(v1::Started { due_at_ms: *due_at_ms }))
        }
        ScheduleEvent::Delivered { due_at_ms, message_id } => ScheduleEventCase::Delivered(Box::new(v1::Delivered {
            due_at_ms: *due_at_ms,
            message_id: message_id.clone(),
        })),
        ScheduleEvent::Canceled => ScheduleEventCase::Canceled(Box::default()),
        ScheduleEvent::VercelCanceled(cancellation) => {
            ScheduleEventCase::VercelCanceled(Box::new(v1::VercelCanceled {
                cancellation: MessageField::some(cancellation_to_proto(cancellation)),
            }))
        }
        ScheduleEvent::AccessRevoked => ScheduleEventCase::AccessRevoked(Box::default()),
    };
    v1::ScheduleEvent { event: Some(event) }
}

pub(super) fn from_proto_event(value: &v1::ScheduleEvent) -> Result<ScheduleEvent, ScheduleProtoError> {
    match required(value.event.as_ref(), "schedule event")? {
        ScheduleEventCase::Created(created) => Ok(ScheduleEvent::Created {
            id: created.id.clone(),
            channel: channel_from_proto(required(created.channel.as_option(), "created channel")?)?,
            owner: owner_from_proto(required(created.owner.as_option(), "created owner")?)?,
            spec: Box::new(spec_from_proto(required(created.spec.as_option(), "created spec")?)?),
            vercel: created
                .vercel
                .as_option()
                .map(vercel_from_proto)
                .transpose()?
                .map(Box::new),
        }),
        ScheduleEventCase::Started(started) => Ok(ScheduleEvent::Started {
            due_at_ms: started.due_at_ms,
        }),
        ScheduleEventCase::Delivered(delivered) => Ok(ScheduleEvent::Delivered {
            due_at_ms: delivered.due_at_ms,
            message_id: delivered.message_id.clone(),
        }),
        ScheduleEventCase::Canceled(_) => Ok(ScheduleEvent::Canceled),
        ScheduleEventCase::VercelCanceled(canceled) => Ok(ScheduleEvent::VercelCanceled(cancellation_from_proto(
            required(canceled.cancellation.as_option(), "vercel cancellation")?,
        )?)),
        ScheduleEventCase::AccessRevoked(_) => Ok(ScheduleEvent::AccessRevoked),
    }
}

pub(super) fn to_proto_state(value: &ScheduleState) -> state_v1::ScheduleStateSnapshot {
    state_v1::ScheduleStateSnapshot {
        view: value
            .0
            .as_ref()
            .map(|view| MessageField::some(view_to_proto(view)))
            .unwrap_or_default(),
    }
}

pub(super) fn from_proto_state(value: &state_v1::ScheduleStateSnapshot) -> Result<ScheduleState, ScheduleProtoError> {
    Ok(ScheduleState(value.view.as_option().map(view_from_proto).transpose()?))
}

impl EventEncode for ScheduleEvent {
    type Error = ScheduleEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        EventEncode::encode(&to_proto_event(self))
    }
}

impl EventDecode for ScheduleEvent {
    type Error = ScheduleEventDecodeError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match <v1::ScheduleEvent as EventDecode>::decode(data)? {
            EventDecodeOutcome::Skipped => Ok(EventDecodeOutcome::Skipped),
            EventDecodeOutcome::Decoded(event) => Ok(EventDecodeOutcome::Decoded(from_proto_event(&event)?)),
        }
    }
}

impl EventType for ScheduleEvent {
    type Error = ScheduleEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Created { .. } => v1::Created::FULL_NAME,
            Self::Started { .. } => v1::Started::FULL_NAME,
            Self::Delivered { .. } => v1::Delivered::FULL_NAME,
            Self::Canceled => v1::Canceled::FULL_NAME,
            Self::VercelCanceled(_) => v1::VercelCanceled::FULL_NAME,
            Self::AccessRevoked => v1::AccessRevoked::FULL_NAME,
        })
    }
}

impl StateSnapshot for ScheduleState {
    type Payload = Self;
}

impl AsRef<Self> for ScheduleState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for ScheduleState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::ScheduleStateSnapshot as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for ScheduleState {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match <state_v1::ScheduleStateSnapshot as SnapshotPayloadEncode>::encode(&to_proto_state(self)) {
            Ok(encoded) => Ok(encoded),
            Err(never) => match never {},
        }
    }
}

impl SnapshotPayloadDecode for ScheduleState {
    type Error = ScheduleSnapshotDecodeError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let snapshot = <state_v1::ScheduleStateSnapshot as SnapshotPayloadDecode>::decode(payload)?;
        Ok(from_proto_state(&snapshot)?)
    }
}
