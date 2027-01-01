use std::collections::{BTreeMap, BTreeSet};

use trogon_decider::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogon_decider_runtime::{InvalidSnapshotTypeNameError, SnapshotType, SnapshotTypeName};
use trogonai_board_coordination_proto::pull_watchers::{PullWatcherEventCase, v1};

use super::{
    PullWatcherEvolveError,
    constants::SNAPSHOT_TYPE,
    proto::{
        inbox_change_from_proto, inbox_event_from_proto, match_change_from_proto, pending_from_proto,
        registration_from_proto,
    },
    values::{InboxChange, InboxEvent, MatchChange, Pending, PendingInbox, Registration},
};

/// Folded pull journal of one watcher owner on one board.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PullWatcherState {
    after: u64,
    registrations: Vec<Registration>,
    pending: BTreeMap<String, Pending>,
    wake_after_ms: u64,
    history: Vec<InboxEvent>,
    inbox: BTreeMap<String, PendingInbox>,
}

impl PullWatcherState {
    pub fn registration(&self) -> Option<&Registration> {
        self.registrations.last()
    }

    pub fn registration_at(&self, position: u64) -> Option<&Registration> {
        self.registrations.iter().rev().find(|r| r.activation < position)
    }

    pub fn after(&self) -> u64 {
        self.after
    }

    pub fn wake_after_ms(&self) -> u64 {
        self.wake_after_ms
    }

    pub fn pending(&self, id: &str) -> Option<&Pending> {
        self.pending.get(id)
    }

    pub fn wake_due(&self, now: u64) -> bool {
        self.registration().and_then(Registration::wake).is_some()
            && self.wake_after_ms <= now
            && !self.heads(now).is_empty()
    }

    /// The oldest ready match of every (watcher, thread) lane.
    pub fn heads(&self, now: u64) -> Vec<&Pending> {
        let mut ordered: Vec<_> = self.pending.values().collect();
        ordered.sort_unstable_by(|a, b| {
            a.source
                .position
                .cmp(&b.source.position)
                .then(a.source.watcher.cmp(&b.source.watcher))
        });
        let mut lanes = BTreeSet::new();
        ordered
            .into_iter()
            .filter(|item| lanes.insert((item.source.watcher.as_str(), item.source.thread.as_str())) && item.ready(now))
            .collect()
    }

    /// The match leased under `token`, which is unique per lease.
    pub fn leased_match(&self, token: &str) -> Option<&Pending> {
        self.pending
            .values()
            .find(|item| item.lease.as_ref().is_some_and(|lease| lease.key == token))
    }

    /// The inbox event leased under `token`, which is unique per lease.
    pub fn leased_inbox(&self, token: &str) -> Option<&PendingInbox> {
        self.inbox
            .values()
            .find(|item| item.lease.as_ref().is_some_and(|lease| lease.key == token))
    }

    pub fn has_inbox(&self, key: &str) -> bool {
        self.registration()
            .is_some_and(|registration| registration.sync().iter().any(|entry| entry.key == key))
    }

    pub fn inbox_history(&self) -> &[InboxEvent] {
        &self.history
    }

    pub fn inbox_event(&self, key: &str, id: &str) -> Option<&InboxEvent> {
        self.history.iter().find(|event| event.key == key && event.id == id)
    }

    pub fn inbox_pending(&self, key: &str, id: &str) -> Option<&PendingInbox> {
        self.inbox.get(id).filter(|item| item.event.key == key)
    }

    /// The oldest ready inbox event of every thread under `key`.
    pub fn inbox_heads(&self, key: &str, now: u64) -> Vec<&PendingInbox> {
        let mut pending: Vec<_> = self.inbox.values().filter(|item| item.event.key == key).collect();
        pending.sort_unstable_by_key(|item| item.position);
        let mut threads = BTreeSet::new();
        pending
            .into_iter()
            .filter(|item| threads.insert(item.event.thread.as_str()) && item.ready(now))
            .collect()
    }

    fn register(&mut self, registration: Registration) {
        if self.registrations.is_empty() {
            self.after = registration.activation;
        }
        if self.registrations.last().is_some_and(|current| {
            current.wake != registration.wake
                || current.watch != registration.watch
                || current.sync != registration.sync
        }) {
            self.wake_after_ms = 0;
        }
        if let Some(current) = self.registrations.last_mut()
            && current.activation == registration.activation
            && current.watch == registration.watch
            && current.sync == registration.sync
        {
            *current = registration;
        } else {
            self.registrations.push(registration);
        }
    }

    fn scan(&mut self, through: u64, matches: Vec<Pending>) {
        self.after = through;
        self.pending
            .extend(matches.into_iter().map(|item| (item.id.clone(), item)));
        // Retain the registration that applies to the next record and any newer versions.
        if let Some(active) = self.registrations.iter().rposition(|r| r.activation <= through) {
            self.registrations.drain(..active);
        }
    }

    fn change_matches(&mut self, changes: Vec<MatchChange>) {
        for change in changes {
            match change {
                MatchChange::Set(item) => {
                    self.pending.insert(item.id.clone(), item);
                }
                MatchChange::Remove(id) => {
                    self.pending.remove(&id);
                }
            }
        }
    }

    fn receive(&mut self, events: Vec<InboxEvent>) {
        for event in events {
            if self.history.iter().any(|previous| previous.id == event.id) {
                continue;
            }
            self.inbox.insert(
                event.id.clone(),
                PendingInbox {
                    event: event.clone(),
                    position: self.history.len(),
                    attempts: 0,
                    lease: None,
                    retry_at_ms: None,
                },
            );
            self.history.push(event);
        }
    }

    fn change_inbox(&mut self, changes: Vec<InboxChange>) {
        for change in changes {
            match change {
                InboxChange::Set(item) => {
                    self.inbox.insert(item.event.id.clone(), *item);
                }
                InboxChange::Remove(id) => {
                    self.inbox.remove(&id);
                }
            }
        }
    }
}

impl Evolve<v1::PullWatcherEvent> for PullWatcherState {
    type Error = PullWatcherEvolveError;

    fn evolve(self, event: &v1::PullWatcherEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.event.as_ref() {
            Some(PullWatcherEventCase::Registered(event)) => {
                let registration = event
                    .registration
                    .as_option()
                    .ok_or(PullWatcherEvolveError::Invalid("registration"))?;
                state.register(registration_from_proto(registration)?);
            }
            Some(PullWatcherEventCase::Scanned(event)) => {
                let matches = event.matches.iter().map(pending_from_proto).collect::<Result<_, _>>()?;
                state.scan(event.through, matches);
            }
            Some(PullWatcherEventCase::MatchesChanged(event)) => {
                let changes = event
                    .changes
                    .iter()
                    .map(match_change_from_proto)
                    .collect::<Result<_, _>>()?;
                state.change_matches(changes);
            }
            Some(PullWatcherEventCase::WakeReserved(event)) => state.wake_after_ms = event.next_ms,
            Some(PullWatcherEventCase::InboxReceived(event)) => {
                let events = event
                    .events
                    .iter()
                    .map(inbox_event_from_proto)
                    .collect::<Result<_, _>>()?;
                state.receive(events);
            }
            Some(PullWatcherEventCase::InboxChanged(event)) => {
                let changes = event
                    .changes
                    .iter()
                    .map(inbox_change_from_proto)
                    .collect::<Result<_, _>>()?;
                state.change_inbox(changes);
            }
            None => return Err(PullWatcherEvolveError::Invalid("pull watcher event")),
        }
        Ok(state)
    }
}

impl Terminal for PullWatcherState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

impl StateSnapshot for PullWatcherState {
    type Payload = Self;
}

impl AsRef<Self> for PullWatcherState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for PullWatcherState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        SnapshotTypeName::new(SNAPSHOT_TYPE)
    }
}
