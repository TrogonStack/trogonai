use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{self, context::PublishErrorKind, message::PublishMessage, stream};
use board_domain::board::{AccessContext, Principal};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use trogon_decider_nats::{StreamSubject, ensure_stream, subject_current_position};

use crate::{Store, board_id};

mod constants;
mod inbox;
#[cfg(test)]
mod tests;
use constants::{LEASE_MS, MAX_TRIES, PREFIX, RETRIES, STREAM, WAKE_RETRY_MS};
pub use inbox::{InboxAck, InboxDisposition, InboxError, InboxEvent, InboxLease, InboxMatch, InboxPushInput};
use inbox::{InboxChange, InboxState};

pub type WatchDefinitions = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SyncRegistration {
    pub key: String,
    pub platform: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct VercelWakeTarget {
    pub team_id: String,
    pub project_id: String,
    pub environment: String,
    pub path: String,
    pub branch: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Registration {
    owner: Principal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workflow_repository_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wake: Option<VercelWakeTarget>,
    activation: u64,
    pub watch: WatchDefinitions,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sync: Vec<SyncRegistration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sync_activation: Option<u64>,
    pub hash: String,
}

impl Registration {
    pub fn owner(&self) -> &Principal {
        &self.owner
    }

    pub fn wake(&self) -> Option<&VercelWakeTarget> {
        self.wake.as_ref()
    }

    pub fn workflow_repository_id(&self) -> Option<&str> {
        self.workflow_repository_id.as_deref()
    }

    pub fn sync(&self) -> &[SyncRegistration] {
        &self.sync
    }

    pub fn accepts_sync(&self, key: &str, position: u64) -> bool {
        self.sync_activation.is_some_and(|activation| activation < position)
            && self
                .sync
                .iter()
                .any(|entry| entry.key == key && entry.platform == "slack")
    }

    pub fn owner_id(&self) -> String {
        match &self.owner {
            Principal::Person(id) | Principal::Workload(id) => id.clone().into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct MatchSource {
    pub position: u64,
    pub watcher: String,
    pub thread: String,
}

#[derive(Clone, Debug)]
pub struct Claimable {
    pub id: String,
    pub source: MatchSource,
}

pub struct ClaimCheck {
    pub id: String,
    pub visible: bool,
}

#[derive(Debug)]
pub struct LeasedMatch {
    pub id: String,
    pub source: MatchSource,
    pub lease: String,
    pub attempt: u8,
}

#[derive(Debug, thiserror::Error)]
pub enum PullWatcherError {
    #[error("watcher registration is missing")]
    NoRegistration,
    #[error("match is missing")]
    NoMatch,
    #[error("the match belongs to another lease")]
    StaleLease,
    #[error("watcher state changed concurrently")]
    Contended,
}

#[derive(Clone, Deserialize, Serialize)]
struct Lease {
    key: String,
    until_ms: u64,
}

#[derive(Clone, Deserialize, Serialize)]
struct Pending {
    id: String,
    source: MatchSource,
    attempts: u8,
    lease: Option<Lease>,
    retry_at_ms: Option<u64>,
}

impl Pending {
    fn ready(&self, now: u64) -> bool {
        self.lease.as_ref().is_none_or(|lease| lease.until_ms <= now)
            && self.retry_at_ms.is_none_or(|retry| retry <= now)
    }
}

#[derive(Clone, Deserialize, Serialize)]
enum MatchChange {
    Set(Pending),
    Remove(String),
}

#[derive(Deserialize, Serialize)]
enum Entry {
    Registered(Box<Registration>),
    Scanned { through: u64, matches: Vec<Pending> },
    Changed(Vec<MatchChange>),
    WakeReserved { next_ms: u64 },
    InboxReceived(Vec<InboxEvent>),
    InboxChanged(Vec<InboxChange>),
}

#[derive(Clone, Default)]
struct State {
    after: u64,
    registrations: Vec<Registration>,
    pending: BTreeMap<String, Pending>,
    wake_after_ms: u64,
    inbox: InboxState,
}

impl State {
    fn apply(&mut self, entry: Entry) {
        match entry {
            Entry::Registered(registration) => {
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
                    *current = *registration;
                } else {
                    self.registrations.push(*registration);
                }
            }
            Entry::Scanned { through, matches } => {
                self.after = through;
                self.pending
                    .extend(matches.into_iter().map(|item| (item.id.clone(), item)));
                // Retain the registration that applies to the next record and any newer versions.
                if let Some(active) = self.registrations.iter().rposition(|r| r.activation <= through) {
                    self.registrations.drain(..active);
                }
            }
            Entry::Changed(changes) => {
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
            Entry::WakeReserved { next_ms } => self.wake_after_ms = next_ms,
            Entry::InboxReceived(events) => self.inbox.receive(events),
            Entry::InboxChanged(changes) => self.inbox.change(changes),
        }
    }
}

#[derive(Clone)]
pub struct WatchSnapshot {
    subject: StreamSubject,
    revision: u64,
    state: Arc<State>,
}

impl WatchSnapshot {
    pub fn registration(&self) -> Option<&Registration> {
        self.state.registrations.last()
    }

    pub fn registration_at(&self, position: u64) -> Option<&Registration> {
        self.state.registrations.iter().rev().find(|r| r.activation < position)
    }

    pub fn after(&self) -> u64 {
        self.state.after
    }

    pub fn wake_due(&self, now: u64) -> bool {
        self.registration().and_then(Registration::wake).is_some()
            && self.state.wake_after_ms <= now
            && !self.heads(now).is_empty()
    }

    pub fn claimable(&self, now: u64) -> Vec<Claimable> {
        self.heads(now)
            .into_iter()
            .map(|item| Claimable {
                id: item.id.clone(),
                source: item.source.clone(),
            })
            .collect()
    }

    fn heads(&self, now: u64) -> Vec<&Pending> {
        let mut ordered: Vec<_> = self.state.pending.values().collect();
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
}

pub struct PullWatchers {
    js: jetstream::Context,
    stream: stream::Stream,
    cache: Mutex<BTreeMap<String, WatchSnapshot>>,
}

impl Store {
    pub async fn pull_watchers(&self) -> Result<&PullWatchers> {
        self.pull_watchers
            .get_or_try_init(|| PullWatchers::open(self.js.clone()))
            .await
    }
}

impl PullWatchers {
    async fn open(js: jetstream::Context) -> Result<Self> {
        let stream = ensure_stream(
            &js,
            stream::Config {
                name: STREAM.into(),
                subjects: vec![format!("{PREFIX}.*.*")],
                ..Default::default()
            },
        )
        .await?;
        Ok(Self {
            js,
            stream,
            cache: Mutex::default(),
        })
    }

    async fn cache_snapshot(&self, snapshot: &WatchSnapshot) {
        let mut cache = self.cache.lock().await;
        let subject = snapshot.subject.as_str();
        if cache.get(subject).is_none_or(|old| old.revision <= snapshot.revision) {
            cache.insert(subject.to_owned(), snapshot.clone());
        }
    }

    async fn load(&self, subject: StreamSubject) -> Result<WatchSnapshot> {
        let head = subject_current_position(&self.stream, &subject)
            .await?
            .map_or(0, |position| position.as_u64());
        let cached = self.cache.lock().await.get(subject.as_str()).cloned();
        if let Some(snapshot) = cached.as_ref().filter(|current| current.revision >= head) {
            return Ok(snapshot.clone());
        }
        let (mut state, mut next) = cached.map_or_else(
            || (State::default(), 1),
            |snapshot| ((*snapshot.state).clone(), snapshot.revision.saturating_add(1)),
        );
        while next <= head {
            let record = self
                .stream
                .get_first_raw_message_by_subject(subject.as_str(), next)
                .await?;
            ensure!(
                record.subject.as_str() == subject.as_str() && (next..=head).contains(&record.sequence),
                "watcher journal record outside the snapshot"
            );
            state.apply(serde_json::from_slice(&record.payload)?);
            if record.sequence == head {
                break;
            }
            next = record
                .sequence
                .checked_add(1)
                .context("watcher journal sequence exhausted")?;
        }
        let snapshot = WatchSnapshot {
            subject,
            revision: head,
            state: Arc::new(state),
        };
        self.cache_snapshot(&snapshot).await;
        Ok(snapshot)
    }

    async fn append(&self, snapshot: &WatchSnapshot, entry: Entry) -> Result<bool> {
        let publish = PublishMessage::build()
            .payload(serde_json::to_vec(&entry)?.into())
            .expected_stream(STREAM)
            .expected_last_subject_sequence(snapshot.revision);
        match self
            .js
            .send_publish(snapshot.subject.as_str().to_owned(), publish)
            .await?
            .await
        {
            Ok(ack) => {
                let mut state = (*snapshot.state).clone();
                state.apply(entry);
                self.cache_snapshot(&WatchSnapshot {
                    subject: snapshot.subject.clone(),
                    revision: ack.sequence,
                    state: Arc::new(state),
                })
                .await;
                Ok(true)
            }
            Err(error) if error.kind() == PublishErrorKind::WrongLastSequence => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn snapshot(&self, board: &str, owner: &Principal) -> Result<WatchSnapshot> {
        board_id(board)?;
        let hash = Sha256::digest(serde_json::to_vec(owner)?);
        self.load(StreamSubject::new(format!("{PREFIX}.{board}.{}", hex::encode(hash)))?)
            .await
    }

    pub async fn list(&self, board: &str) -> Result<Vec<Registration>> {
        board_id(board)?;
        let mut subjects = self.stream.info_with_subjects(format!("{PREFIX}.{board}.*")).await?;
        let mut registrations = Vec::new();
        while let Some(found) = subjects.next().await {
            let (subject, _) = found?;
            if let Some(registration) = self.load(StreamSubject::new(subject)?).await?.registration() {
                registrations.push(registration.clone());
            }
        }
        registrations.sort_by_key(Registration::owner_id);
        Ok(registrations)
    }

    pub async fn register(
        &self,
        board: &str,
        access: &AccessContext,
        watch: WatchDefinitions,
        after: u64,
    ) -> Result<Registration> {
        self.register_with_wake(board, access, watch, after, None).await
    }

    pub async fn register_with_wake(
        &self,
        board: &str,
        access: &AccessContext,
        watch: WatchDefinitions,
        after: u64,
        wake: Option<VercelWakeTarget>,
    ) -> Result<Registration> {
        self.register_with_sync(board, access, watch, after, wake, Vec::new())
            .await
    }

    pub async fn register_with_sync(
        &self,
        board: &str,
        access: &AccessContext,
        watch: WatchDefinitions,
        after: u64,
        wake: Option<VercelWakeTarget>,
        sync: Vec<SyncRegistration>,
    ) -> Result<Registration> {
        let owner = &access.principal;
        let workflow_repository_id = match owner {
            Principal::Workload(_) => access.github.as_deref().map(|identity| &identity.repository_id),
            Principal::Person(_) => None,
        };
        let mut canonical: Vec<_> = watch
            .iter()
            .map(|(id, tail)| serde_json::to_value((id, tail)))
            .collect::<Result<_, _>>()?;
        if !sync.is_empty() {
            let mut entries: Vec<_> = sync.iter().map(|entry| (&entry.key, &entry.platform)).collect();
            entries.sort_unstable();
            canonical.push(serde_json::to_value(("sync", entries))?);
        }
        let hash = hex::encode(&Sha256::digest(serde_json::to_vec(&canonical)?)[..16]);
        for _ in 0..RETRIES {
            let snapshot = self.snapshot(board, owner).await?;
            let mut registration = match snapshot.registration() {
                Some(existing) if existing.watch == watch && existing.sync == sync => {
                    if existing.workflow_repository_id.as_ref() == workflow_repository_id && existing.wake == wake {
                        return Ok(existing.clone());
                    }
                    existing.clone()
                }
                existing => {
                    let activation =
                        existing.map_or(after, |existing| after.max(existing.activation).max(snapshot.after()));
                    let sync_activation = if sync.is_empty() {
                        None
                    } else if let Some(existing) = existing.filter(|existing| existing.sync == sync) {
                        existing.sync_activation
                    } else {
                        Some(activation)
                    };
                    Registration {
                        owner: owner.clone(),
                        workflow_repository_id: None,
                        wake: None,
                        activation,
                        watch: watch.clone(),
                        sync: sync.clone(),
                        sync_activation,
                        hash: hash.clone(),
                    }
                }
            };
            registration.workflow_repository_id = workflow_repository_id.cloned();
            registration.wake.clone_from(&wake);
            if self
                .append(&snapshot, Entry::Registered(Box::new(registration.clone())))
                .await?
            {
                return Ok(registration);
            }
        }
        Err(PullWatcherError::Contended.into())
    }

    pub async fn advance(&self, snapshot: &WatchSnapshot, through: u64, sources: Vec<MatchSource>) -> Result<bool> {
        ensure!(snapshot.registration().is_some(), PullWatcherError::NoRegistration);
        ensure!(
            through > snapshot.after()
                && sources
                    .iter()
                    .all(|m| m.position > snapshot.after() && m.position <= through),
            "invalid watcher checkpoint advance"
        );
        let matches = sources
            .into_iter()
            .map(|source| {
                let hash = Sha256::digest(serde_json::to_vec(&(
                    snapshot.subject.as_str(),
                    source.position,
                    &source.watcher,
                    &source.thread,
                ))?);
                anyhow::Ok(Pending {
                    id: hex::encode(&hash[..16]),
                    source,
                    attempts: 0,
                    lease: None,
                    retry_at_ms: None,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.append(snapshot, Entry::Scanned { through, matches }).await
    }

    pub async fn reserve_wake(&self, snapshot: &WatchSnapshot, now: u64) -> Result<bool> {
        if !snapshot.wake_due(now) {
            return Ok(false);
        }
        self.append(
            snapshot,
            Entry::WakeReserved {
                next_ms: now.saturating_add(WAKE_RETRY_MS),
            },
        )
        .await
    }

    pub async fn claim(
        &self,
        snapshot: &WatchSnapshot,
        now: u64,
        limit: usize,
        visibility: Vec<ClaimCheck>,
    ) -> Result<Option<Vec<LeasedMatch>>> {
        let visibility: BTreeMap<_, _> = visibility.into_iter().map(|check| (check.id, check.visible)).collect();
        let mut changes = Vec::new();
        let mut leased = Vec::new();
        for head in snapshot.heads(now) {
            let Some(visible) = visibility.get(&head.id) else {
                continue;
            };
            if leased.len() >= limit {
                break;
            }
            let attempt = head.attempts + u8::from(head.lease.is_some());
            if !visible || attempt >= MAX_TRIES {
                changes.push(MatchChange::Remove(head.id.clone()));
                continue;
            }
            let mut entropy = [0u8; 16];
            getrandom::fill(&mut entropy).map_err(|_| anyhow::anyhow!("watcher lease entropy unavailable"))?;
            let token: String = entropy.iter().map(|byte| format!("{byte:02x}")).collect();
            leased.push(LeasedMatch {
                id: head.id.clone(),
                source: head.source.clone(),
                lease: token.clone(),
                attempt,
            });
            changes.push(MatchChange::Set(Pending {
                attempts: attempt,
                lease: Some(Lease {
                    key: token,
                    until_ms: now.saturating_add(LEASE_MS),
                }),
                retry_at_ms: None,
                ..head.clone()
            }));
        }
        if changes.is_empty() || self.append(snapshot, Entry::Changed(changes)).await? {
            Ok(Some(leased))
        } else {
            Ok(None)
        }
    }

    pub async fn ack(
        &self,
        board: &str,
        owner: &Principal,
        id: &str,
        token: &str,
        retry: bool,
        now: u64,
    ) -> Result<()> {
        for _ in 0..RETRIES {
            let snapshot = self.snapshot(board, owner).await?;
            let item = snapshot.state.pending.get(id).ok_or(PullWatcherError::NoMatch)?;
            ensure!(
                item.lease.as_ref().is_some_and(|lease| lease.key == token),
                PullWatcherError::StaleLease
            );
            let attempts = item.attempts + 1;
            let change = if retry && attempts < MAX_TRIES {
                let delay = (1_000u64 << (attempts - 1)).min(30_000);
                MatchChange::Set(Pending {
                    attempts,
                    lease: None,
                    retry_at_ms: Some(now.saturating_add(delay)),
                    ..item.clone()
                })
            } else {
                MatchChange::Remove(id.to_owned())
            };
            if self.append(&snapshot, Entry::Changed(vec![change])).await? {
                return Ok(());
            }
        }
        Err(PullWatcherError::Contended.into())
    }
}
