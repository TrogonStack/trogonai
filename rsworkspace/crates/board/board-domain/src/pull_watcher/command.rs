use std::collections::{BTreeMap, BTreeSet};

use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_board_coordination_proto::pull_watchers::{PullWatcherEventCase, v1};

use super::{
    PullWatcherDecideError,
    constants::{LEASE_MS, MAX_TRIES, RETRY_BASE_MS, RETRY_MAX_MS, WAKE_RETRY_MS},
    proto::{
        event, inbox_change_to_proto, inbox_event_to_proto, match_change_to_proto, pending_to_proto,
        registration_to_proto,
    },
    state::PullWatcherState,
    values::{
        InboxChange, InboxEvent, Lease, MatchChange, Pending, PendingInbox, Registration, SyncRegistration,
        VercelWakeTarget, WatchDefinitions,
    },
};
use crate::board::Principal;

/// One write to a watcher owner's pull journal. `subject` is the journal stream.
#[derive(Clone, Debug)]
pub struct PullWatcherCommand {
    pub subject: String,
    pub action: PullWatcherAction,
}

#[derive(Clone, Debug)]
pub struct RegisterWatcher {
    pub owner: Principal,
    pub workflow_repository_id: Option<String>,
    pub wake: Option<VercelWakeTarget>,
    pub watch: WatchDefinitions,
    pub sync: Vec<SyncRegistration>,
    pub after: u64,
    pub hash: String,
}

#[derive(Clone, Debug)]
pub enum PullWatcherAction {
    Register(Box<RegisterWatcher>),
    /// Advances the checkpoint observed at `after` through `through`.
    Advance {
        after: u64,
        through: u64,
        matches: Vec<Pending>,
    },
    ReserveWake {
        now: u64,
    },
    /// Leases up to `limit` ready heads, one pre-generated token per lease.
    Claim {
        now: u64,
        limit: usize,
        visibility: BTreeMap<String, bool>,
        tokens: Vec<String>,
    },
    Ack {
        id: String,
        token: String,
        retry: bool,
        now: u64,
    },
    PushInbox {
        key: String,
        events: Vec<InboxEvent>,
    },
    PullInbox {
        key: String,
        limit: usize,
        now: u64,
        visible: Vec<String>,
        tokens: Vec<String>,
    },
    AckInbox {
        key: String,
        id: String,
        lease: String,
        retry: bool,
        now: u64,
    },
}

fn retry_at(now: u64, attempts: u8) -> u64 {
    let delay = (RETRY_BASE_MS << (attempts.saturating_sub(1))).min(RETRY_MAX_MS);
    now.saturating_add(delay)
}

fn lease(token: &str, now: u64) -> Lease {
    Lease {
        key: token.to_owned(),
        until_ms: now.saturating_add(LEASE_MS),
    }
}

fn register(state: &PullWatcherState, command: &RegisterWatcher) -> Result<Registration, PullWatcherDecideError> {
    let mut registration = match state.registration() {
        Some(existing) if existing.watch == command.watch && existing.sync == command.sync => {
            if existing.workflow_repository_id == command.workflow_repository_id && existing.wake == command.wake {
                return Err(PullWatcherDecideError::Unchanged(Box::new(existing.clone())));
            }
            existing.clone()
        }
        existing => {
            let activation = existing.map_or(command.after, |existing| {
                command.after.max(existing.activation).max(state.after())
            });
            let sync_activation = if command.sync.is_empty() {
                None
            } else if let Some(existing) = existing.filter(|existing| existing.sync == command.sync) {
                existing.sync_activation
            } else {
                Some(activation)
            };
            Registration {
                owner: command.owner.clone(),
                workflow_repository_id: None,
                wake: None,
                activation,
                watch: command.watch.clone(),
                sync: command.sync.clone(),
                sync_activation,
                hash: command.hash.clone(),
            }
        }
    };
    registration
        .workflow_repository_id
        .clone_from(&command.workflow_repository_id);
    registration.wake.clone_from(&command.wake);
    Ok(registration)
}

fn advance(
    state: &PullWatcherState,
    after: u64,
    through: u64,
    matches: &[Pending],
) -> Result<v1::PullWatcherEvent, PullWatcherDecideError> {
    if state.registration().is_none() {
        return Err(PullWatcherDecideError::NoRegistration);
    }
    if state.after() != after {
        return Err(PullWatcherDecideError::Stale);
    }
    if through <= after
        || !matches
            .iter()
            .all(|item| item.source.position > after && item.source.position <= through)
    {
        return Err(PullWatcherDecideError::InvalidAdvance);
    }
    Ok(event(PullWatcherEventCase::Scanned(Box::new(v1::Scanned {
        through,
        matches: matches.iter().map(pending_to_proto).collect(),
    }))))
}

fn claim(
    state: &PullWatcherState,
    now: u64,
    limit: usize,
    visibility: &BTreeMap<String, bool>,
    tokens: &[String],
) -> Vec<MatchChange> {
    let mut tokens = tokens.iter();
    let mut leased = 0;
    let mut changes = Vec::new();
    for head in state.heads(now) {
        let Some(visible) = visibility.get(&head.id) else {
            continue;
        };
        if leased >= limit {
            break;
        }
        let attempt = head.attempts + u8::from(head.lease.is_some());
        if !visible || attempt >= MAX_TRIES {
            changes.push(MatchChange::Remove(head.id.clone()));
            continue;
        }
        let Some(token) = tokens.next() else {
            break;
        };
        leased += 1;
        changes.push(MatchChange::Set(Pending {
            attempts: attempt,
            lease: Some(lease(token, now)),
            retry_at_ms: None,
            ..head.clone()
        }));
    }
    changes
}

fn ack(
    state: &PullWatcherState,
    id: &str,
    token: &str,
    retry: bool,
    now: u64,
) -> Result<MatchChange, PullWatcherDecideError> {
    let item = state.pending(id).ok_or(PullWatcherDecideError::NoMatch)?;
    if item.lease.as_ref().is_none_or(|lease| lease.key != token) {
        return Err(PullWatcherDecideError::StaleLease);
    }
    let attempts = item.attempts + 1;
    Ok(if retry && attempts < MAX_TRIES {
        MatchChange::Set(Pending {
            attempts,
            lease: None,
            retry_at_ms: Some(retry_at(now, attempts)),
            ..item.clone()
        })
    } else {
        MatchChange::Remove(id.to_owned())
    })
}

fn push_inbox(
    state: &PullWatcherState,
    key: &str,
    events: &[InboxEvent],
) -> Result<Vec<InboxEvent>, PullWatcherDecideError> {
    if !state.has_inbox(key) {
        return Err(PullWatcherDecideError::NoRegistration);
    }
    let mut seen = BTreeSet::new();
    Ok(events
        .iter()
        .filter(|event| state.inbox_event(key, &event.id).is_none() && seen.insert(event.id.as_str()))
        .cloned()
        .collect())
}

fn pull_inbox(
    state: &PullWatcherState,
    key: &str,
    limit: usize,
    now: u64,
    visible: &[String],
    tokens: &[String],
) -> Result<Vec<InboxChange>, PullWatcherDecideError> {
    if !state.has_inbox(key) {
        return Err(PullWatcherDecideError::NoRegistration);
    }
    let mut tokens = tokens.iter();
    let mut changes = Vec::new();
    for head in state
        .inbox_heads(key, now)
        .into_iter()
        .filter(|item| visible.contains(&item.event.id))
        .take(limit)
    {
        let attempt = head.attempts + u8::from(head.lease.is_some());
        if attempt >= MAX_TRIES {
            changes.push(InboxChange::Remove(head.event.id.clone()));
            continue;
        }
        let Some(token) = tokens.next() else {
            break;
        };
        changes.push(InboxChange::Set(Box::new(PendingInbox {
            lease: Some(lease(token, now)),
            attempts: attempt,
            retry_at_ms: None,
            ..head.clone()
        })));
    }
    Ok(changes)
}

fn ack_inbox(
    state: &PullWatcherState,
    key: &str,
    id: &str,
    token: &str,
    retry: bool,
    now: u64,
) -> Result<InboxChange, PullWatcherDecideError> {
    if !state.has_inbox(key) {
        return Err(PullWatcherDecideError::NoRegistration);
    }
    let item = state.inbox_pending(key, id).ok_or(PullWatcherDecideError::NoMatch)?;
    if item.lease.as_ref().is_none_or(|lease| lease.key != token) {
        return Err(PullWatcherDecideError::StaleLease);
    }
    let attempts = item.attempts + 1;
    Ok(if retry && attempts < MAX_TRIES {
        InboxChange::Set(Box::new(PendingInbox {
            attempts,
            lease: None,
            retry_at_ms: Some(retry_at(now, attempts)),
            ..item.clone()
        }))
    } else {
        InboxChange::Remove(id.to_owned())
    })
}

fn matches_changed(changes: &[MatchChange]) -> Result<v1::PullWatcherEvent, PullWatcherDecideError> {
    if changes.is_empty() {
        return Err(PullWatcherDecideError::NoChanges);
    }
    Ok(event(PullWatcherEventCase::MatchesChanged(Box::new(
        v1::MatchesChanged {
            changes: changes.iter().map(match_change_to_proto).collect(),
        },
    ))))
}

fn inbox_changed(changes: &[InboxChange]) -> Result<v1::PullWatcherEvent, PullWatcherDecideError> {
    if changes.is_empty() {
        return Err(PullWatcherDecideError::NoChanges);
    }
    Ok(event(PullWatcherEventCase::InboxChanged(Box::new(v1::InboxChanged {
        changes: changes.iter().map(inbox_change_to_proto).collect(),
    }))))
}

impl Decider for PullWatcherCommand {
    type StreamId = str;
    type State = PullWatcherState;
    type Event = v1::PullWatcherEvent;
    type DecideError = PullWatcherDecideError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.subject
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let event = match &command.action {
            PullWatcherAction::Register(input) => {
                let registration = register(state, input)?;
                event(PullWatcherEventCase::Registered(Box::new(v1::Registered {
                    registration: registration_to_proto(&registration).into(),
                })))
            }
            PullWatcherAction::Advance {
                after,
                through,
                matches,
            } => advance(state, *after, *through, matches)?,
            PullWatcherAction::ReserveWake { now } => {
                if !state.wake_due(*now) {
                    return Err(PullWatcherDecideError::NotDue);
                }
                event(PullWatcherEventCase::WakeReserved(Box::new(v1::WakeReserved {
                    next_ms: now.saturating_add(WAKE_RETRY_MS),
                })))
            }
            PullWatcherAction::Claim {
                now,
                limit,
                visibility,
                tokens,
            } => matches_changed(&claim(state, *now, *limit, visibility, tokens))?,
            PullWatcherAction::Ack { id, token, retry, now } => {
                matches_changed(&[ack(state, id, token, *retry, *now)?])?
            }
            PullWatcherAction::PushInbox { key, events } => {
                let received = push_inbox(state, key, events)?;
                if received.is_empty() {
                    return Err(PullWatcherDecideError::NoChanges);
                }
                event(PullWatcherEventCase::InboxReceived(Box::new(v1::InboxReceived {
                    events: received.iter().map(inbox_event_to_proto).collect(),
                })))
            }
            PullWatcherAction::PullInbox {
                key,
                limit,
                now,
                visible,
                tokens,
            } => inbox_changed(&pull_inbox(state, key, *limit, *now, visible, tokens)?)?,
            PullWatcherAction::AckInbox {
                key,
                id,
                lease,
                retry,
                now,
            } => inbox_changed(&[ack_inbox(state, key, id, lease, *retry, *now)?])?,
        };
        Ok(Decision::event(event))
    }
}
