//! Conversions between pull watcher values and their stored protobuf form.

use buffa::MessageField;
use trogonai_proto::board::pull_watchers::{InboxChangeCase, MatchChangeCase, PullWatcherEventCase, v1};
use trogonai_proto::board::v1 as board_v1;
use trogonai_proto::board::v1::__buffa::oneof::principal::Kind as PrincipalKind;

use super::{
    PullWatcherEvolveError,
    values::{
        InboxChange, InboxEvent, Lease, MatchChange, MatchSource, Pending, PendingInbox, Registration,
        SyncRegistration, VercelWakeTarget,
    },
};
use crate::board::{Principal, PrincipalId};

type Result<T> = std::result::Result<T, PullWatcherEvolveError>;

fn required<'a, T>(value: Option<&'a T>, field: &'static str) -> Result<&'a T> {
    value.ok_or(PullWatcherEvolveError::Invalid(field))
}

fn attempts(value: u32) -> Result<u8> {
    u8::try_from(value).map_err(|_| PullWatcherEvolveError::Invalid("attempts"))
}

fn principal_to_proto(value: &Principal) -> board_v1::Principal {
    let id = |id: &PrincipalId| {
        Box::new(board_v1::PrincipalId {
            value: id.as_str().to_owned(),
        })
    };
    let kind = match value {
        Principal::Person(value) => PrincipalKind::Person(id(value)),
        Principal::Workload(value) => PrincipalKind::Workload(id(value)),
    };
    board_v1::Principal { kind: Some(kind) }
}

fn principal_from_proto(value: &board_v1::Principal) -> Result<Principal> {
    let id = |id: &board_v1::PrincipalId| {
        PrincipalId::try_from(id.value.clone()).map_err(|_| PullWatcherEvolveError::Invalid("owner"))
    };
    match required(value.kind.as_ref(), "owner")? {
        PrincipalKind::Person(value) => Ok(Principal::Person(id(value)?)),
        PrincipalKind::Workload(value) => Ok(Principal::Workload(id(value)?)),
    }
}

pub(super) fn registration_to_proto(value: &Registration) -> v1::Registration {
    v1::Registration {
        owner: MessageField::some(principal_to_proto(&value.owner)),
        workflow_repository_id: value.workflow_repository_id.clone(),
        wake: value.wake.as_ref().map_or_else(MessageField::none, |wake| {
            MessageField::some(v1::VercelWakeTarget {
                team_id: wake.team_id.clone(),
                project_id: wake.project_id.clone(),
                environment: wake.environment.clone(),
                path: wake.path.clone(),
                branch: wake.branch.clone(),
            })
        }),
        activation: value.activation,
        watch: value
            .watch
            .iter()
            .map(|(id, tail)| v1::WatchDefinition {
                id: id.clone(),
                tail: tail.clone(),
            })
            .collect(),
        sync: value
            .sync
            .iter()
            .map(|entry| v1::SyncRegistration {
                key: entry.key.clone(),
                platform: entry.platform.clone(),
            })
            .collect(),
        sync_activation: value.sync_activation,
        hash: value.hash.clone(),
    }
}

pub(super) fn registration_from_proto(value: &v1::Registration) -> Result<Registration> {
    Ok(Registration {
        owner: principal_from_proto(required(value.owner.as_option(), "owner")?)?,
        workflow_repository_id: value.workflow_repository_id.clone(),
        wake: value.wake.as_option().map(|wake| VercelWakeTarget {
            team_id: wake.team_id.clone(),
            project_id: wake.project_id.clone(),
            environment: wake.environment.clone(),
            path: wake.path.clone(),
            branch: wake.branch.clone(),
        }),
        activation: value.activation,
        watch: value
            .watch
            .iter()
            .map(|entry| (entry.id.clone(), entry.tail.clone()))
            .collect(),
        sync: value
            .sync
            .iter()
            .map(|entry| SyncRegistration {
                key: entry.key.clone(),
                platform: entry.platform.clone(),
            })
            .collect(),
        sync_activation: value.sync_activation,
        hash: value.hash.clone(),
    })
}

fn lease_to_proto(value: Option<&Lease>) -> MessageField<v1::Lease, buffa::Inline<v1::Lease>> {
    value.map_or_else(MessageField::none, |lease| {
        MessageField::some(v1::Lease {
            key: lease.key.clone(),
            until_ms: lease.until_ms,
        })
    })
}

fn lease_from_proto(value: Option<&v1::Lease>) -> Option<Lease> {
    value.map(|lease| Lease {
        key: lease.key.clone(),
        until_ms: lease.until_ms,
    })
}

pub(super) fn pending_to_proto(value: &Pending) -> v1::PendingMatch {
    v1::PendingMatch {
        id: value.id.clone(),
        source: MessageField::some(v1::MatchSource {
            position: value.source.position,
            watcher: value.source.watcher.clone(),
            thread: value.source.thread.clone(),
        }),
        attempts: u32::from(value.attempts),
        lease: lease_to_proto(value.lease.as_ref()),
        retry_at_ms: value.retry_at_ms,
    }
}

pub(super) fn pending_from_proto(value: &v1::PendingMatch) -> Result<Pending> {
    let source = required(value.source.as_option(), "match source")?;
    Ok(Pending {
        id: value.id.clone(),
        source: MatchSource {
            position: source.position,
            watcher: source.watcher.clone(),
            thread: source.thread.clone(),
        },
        attempts: attempts(value.attempts)?,
        lease: lease_from_proto(value.lease.as_option()),
        retry_at_ms: value.retry_at_ms,
    })
}

pub(super) fn match_change_to_proto(value: &MatchChange) -> v1::MatchChange {
    let change = match value {
        MatchChange::Set(item) => MatchChangeCase::Set(Box::new(pending_to_proto(item))),
        MatchChange::Remove(id) => MatchChangeCase::Remove(id.clone()),
    };
    v1::MatchChange { change: Some(change) }
}

pub(super) fn match_change_from_proto(value: &v1::MatchChange) -> Result<MatchChange> {
    match required(value.change.as_ref(), "match change")? {
        MatchChangeCase::Set(item) => Ok(MatchChange::Set(pending_from_proto(item)?)),
        MatchChangeCase::Remove(id) => Ok(MatchChange::Remove(id.clone())),
    }
}

pub(super) fn inbox_event_to_proto(value: &InboxEvent) -> v1::InboxEvent {
    v1::InboxEvent {
        id: value.id.clone(),
        key: value.key.clone(),
        channel: value.channel.clone(),
        thread: value.thread.clone(),
        event_json: value.event.to_string(),
        raw_json: value.raw_json.clone(),
        received_at_ms: value.received_at_ms,
    }
}

pub(super) fn inbox_event_from_proto(value: &v1::InboxEvent) -> Result<InboxEvent> {
    Ok(InboxEvent {
        id: value.id.clone(),
        key: value.key.clone(),
        channel: value.channel.clone(),
        thread: value.thread.clone(),
        event: serde_json::from_str(&value.event_json).map_err(|_| PullWatcherEvolveError::Invalid("inbox event"))?,
        raw_json: value.raw_json.clone(),
        received_at_ms: value.received_at_ms,
    })
}

fn pending_inbox_to_proto(value: &PendingInbox) -> v1::PendingInbox {
    v1::PendingInbox {
        event: MessageField::some(inbox_event_to_proto(&value.event)),
        position: value.position as u64,
        attempts: u32::from(value.attempts),
        lease: lease_to_proto(value.lease.as_ref()),
        retry_at_ms: value.retry_at_ms,
    }
}

fn pending_inbox_from_proto(value: &v1::PendingInbox) -> Result<PendingInbox> {
    Ok(PendingInbox {
        event: inbox_event_from_proto(required(value.event.as_option(), "inbox event")?)?,
        position: usize::try_from(value.position).map_err(|_| PullWatcherEvolveError::Invalid("inbox position"))?,
        attempts: attempts(value.attempts)?,
        lease: lease_from_proto(value.lease.as_option()),
        retry_at_ms: value.retry_at_ms,
    })
}

pub(super) fn inbox_change_to_proto(value: &InboxChange) -> v1::InboxChange {
    let change = match value {
        InboxChange::Set(item) => InboxChangeCase::Set(Box::new(pending_inbox_to_proto(item))),
        InboxChange::Remove(id) => InboxChangeCase::Remove(id.clone()),
    };
    v1::InboxChange { change: Some(change) }
}

pub(super) fn inbox_change_from_proto(value: &v1::InboxChange) -> Result<InboxChange> {
    match required(value.change.as_ref(), "inbox change")? {
        InboxChangeCase::Set(item) => Ok(InboxChange::Set(Box::new(pending_inbox_from_proto(item)?))),
        InboxChangeCase::Remove(id) => Ok(InboxChange::Remove(id.clone())),
    }
}

pub(super) fn event(case: PullWatcherEventCase) -> v1::PullWatcherEvent {
    v1::PullWatcherEvent { event: Some(case) }
}
