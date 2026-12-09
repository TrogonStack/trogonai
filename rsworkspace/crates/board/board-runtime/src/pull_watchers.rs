use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{self, stream};
use board_domain::board::{AccessContext, Principal};
use board_domain::pull_watcher::{
    LegacyEntry, Pending, PullWatcherAction, PullWatcherCommand, PullWatcherDecideError, PullWatcherEvent,
    PullWatcherState, RegisterWatcher,
};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use trogon_decider_nats::{StreamSubject, ensure_stream, subject_current_position};
use trogon_decider_runtime::{
    CommandError, CommandExecution, ConflictRetryLimit, DiscardAndReplaySnapshotFailure, FrequencySnapshot,
    ReplayChunkSize, Snapshots, StreamPosition, TokioSnapshotTaskScheduler,
};

use crate::legacy_journal::{Journal, JournalError, LegacyEvent, LegacyRecord, legacy_event};
use crate::snapshot::PAGE;
use crate::{Store, board_id};

mod constants;
mod inbox;
use crate::state_cache::StateCache;
pub use board_domain::pull_watcher::{MatchSource, Registration, SyncRegistration, VercelWakeTarget, WatchDefinitions};
use constants::{PREFIX, RETRIES, STREAM};
pub use inbox::{InboxAck, InboxDisposition, InboxError, InboxEvent, InboxLease, InboxMatch, InboxPushInput};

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

impl PullWatcherError {
    fn from_decision(error: PullWatcherDecideError) -> anyhow::Error {
        match error {
            PullWatcherDecideError::NoRegistration => Self::NoRegistration.into(),
            PullWatcherDecideError::NoMatch => Self::NoMatch.into(),
            PullWatcherDecideError::StaleLease => Self::StaleLease.into(),
            other => other.into(),
        }
    }
}

#[derive(Clone)]
pub struct WatchSnapshot {
    subject: StreamSubject,
    revision: u64,
    state: Arc<PullWatcherState>,
}

impl WatchSnapshot {
    pub fn registration(&self) -> Option<&Registration> {
        self.state.registration()
    }

    pub fn registration_at(&self, position: u64) -> Option<&Registration> {
        self.state.registration_at(position)
    }

    pub fn after(&self) -> u64 {
        self.state.after()
    }

    pub fn wake_due(&self, now: u64) -> bool {
        self.state.wake_due(now)
    }

    pub fn claimable(&self, now: u64) -> Vec<Claimable> {
        self.state
            .heads(now)
            .into_iter()
            .map(|item| Claimable {
                id: item.id.clone(),
                source: item.source.clone(),
            })
            .collect()
    }
}

/// How one journal command ended.
enum Outcome {
    Applied(Arc<PullWatcherState>),
    Rejected(PullWatcherDecideError),
    Conflict,
}

/// When a command may append.
#[derive(Clone, Copy)]
enum Guard {
    /// Only while the journal is still at the revision the caller read.
    At(u64),
    /// At the latest revision, deciding again after a concurrent append.
    Latest,
}

fn lease_token() -> Result<String, getrandom::Error> {
    let mut entropy = [0u8; 16];
    getrandom::fill(&mut entropy)?;
    Ok(hex::encode(entropy))
}

fn lease_tokens(count: usize) -> Result<Vec<String>, getrandom::Error> {
    (0..count).map(|_| lease_token()).collect()
}

/// Journal entries written before the decider runtime are JSON [`LegacyEntry`] records.
fn legacy(record: LegacyRecord<'_>) -> Result<LegacyEvent, String> {
    legacy_event(
        &LegacyEntry::decode(record.payload)
            .map_err(|error| error.to_string())?
            .into_event(),
    )
}

pub struct PullWatchers {
    journal: Journal,
    cache: StateCache<PullWatcherState>,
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
            journal: Journal::new(js, stream, STREAM, legacy),
            cache: StateCache::default(),
        })
    }

    async fn load(&self, subject: StreamSubject) -> Result<WatchSnapshot> {
        let head = subject_current_position(self.journal.stream(), &subject)
            .await?
            .map_or(0, StreamPosition::as_u64);
        let cached = self.cache.get(subject.as_str());
        if let Some((revision, state)) = cached.as_ref().filter(|(revision, _)| *revision >= head) {
            return Ok(WatchSnapshot {
                subject,
                revision: *revision,
                state: state.clone(),
            });
        }
        let (after, state) = cached.map_or_else(
            || (0, PullWatcherState::default()),
            |(revision, state)| (revision, (*state).clone()),
        );
        let (revision, state) = self
            .journal
            .replay::<PullWatcherEvent, _>(&subject, after, state)
            .await?;
        let state = Arc::new(state);
        self.cache.put(subject.as_str(), revision, state.clone());
        Ok(WatchSnapshot {
            subject,
            revision,
            state,
        })
    }

    async fn execute(&self, command: &PullWatcherCommand, guard: Guard) -> Result<Outcome> {
        let execution = CommandExecution::new(&self.journal, command)
            .with_snapshot(Snapshots::new(&self.cache, FrequencySnapshot::new(PAGE)))
            .with_task_runtime(TokioSnapshotTaskScheduler)
            .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
            .with_replay_chunk_size(ReplayChunkSize::new(PAGE));
        let execution = match guard {
            Guard::At(revision) => match StreamPosition::try_new(revision) {
                Ok(position) => execution.with_expected_revision(position),
                Err(_) => execution,
            },
            Guard::Latest => execution.with_conflict_retry(ConflictRetryLimit::try_new(RETRIES)?),
        };
        match Box::pin(execution.execute()).await {
            Ok(result) => {
                let state = Arc::new(result.state);
                self.cache
                    .put(&command.subject, result.stream_position.as_u64(), state.clone());
                Ok(Outcome::Applied(state))
            }
            Err(CommandError::Decide(error)) => Ok(Outcome::Rejected(error)),
            Err(CommandError::Append(JournalError::Conflict) | CommandError::PreconditionConflict(_)) => {
                Ok(Outcome::Conflict)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Runs a command that re-decides on the latest journal until it appends.
    async fn commit(
        &self,
        command: &PullWatcherCommand,
    ) -> Result<Result<Arc<PullWatcherState>, PullWatcherDecideError>> {
        match self.execute(command, Guard::Latest).await? {
            Outcome::Applied(state) => Ok(Ok(state)),
            Outcome::Rejected(error) => Ok(Err(error)),
            Outcome::Conflict => Err(PullWatcherError::Contended.into()),
        }
    }

    fn subject(board: &str, owner: &Principal) -> Result<StreamSubject> {
        board_id(board)?;
        let hash = Sha256::digest(serde_json::to_vec(owner)?);
        Ok(StreamSubject::new(format!("{PREFIX}.{board}.{}", hex::encode(hash)))?)
    }

    pub async fn snapshot(&self, board: &str, owner: &Principal) -> Result<WatchSnapshot> {
        self.load(Self::subject(board, owner)?).await
    }

    pub async fn list(&self, board: &str) -> Result<Vec<Registration>> {
        board_id(board)?;
        let mut subjects = self
            .journal
            .stream()
            .info_with_subjects(format!("{PREFIX}.{board}.*"))
            .await?;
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
            Principal::Workload(_) => access.github.as_deref().map(|identity| identity.repository_id.clone()),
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
        let command = PullWatcherCommand {
            subject: Self::subject(board, owner)?.as_str().to_owned(),
            action: PullWatcherAction::Register(Box::new(RegisterWatcher {
                owner: owner.clone(),
                workflow_repository_id,
                wake,
                watch,
                sync,
                after,
                hash,
            })),
        };
        match self.commit(&command).await? {
            Ok(state) => state
                .registration()
                .cloned()
                .context("watcher registration was not recorded"),
            Err(PullWatcherDecideError::Unchanged(registration)) => Ok(*registration),
            Err(error) => Err(PullWatcherError::from_decision(error)),
        }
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
        let command = PullWatcherCommand {
            subject: snapshot.subject.as_str().to_owned(),
            action: PullWatcherAction::Advance {
                after: snapshot.after(),
                through,
                matches,
            },
        };
        Ok(matches!(
            self.execute(&command, Guard::At(snapshot.revision)).await?,
            Outcome::Applied(_)
        ))
    }

    pub async fn reserve_wake(&self, snapshot: &WatchSnapshot, now: u64) -> Result<bool> {
        if !snapshot.wake_due(now) {
            return Ok(false);
        }
        let command = PullWatcherCommand {
            subject: snapshot.subject.as_str().to_owned(),
            action: PullWatcherAction::ReserveWake { now },
        };
        Ok(matches!(
            self.execute(&command, Guard::At(snapshot.revision)).await?,
            Outcome::Applied(_)
        ))
    }

    /// Leases ready heads the caller checked, guarded by the revision `snapshot` was read at.
    ///
    /// Returns `None` when the journal moved since `snapshot`, so the caller reads again.
    pub async fn claim(
        &self,
        snapshot: &WatchSnapshot,
        now: u64,
        limit: usize,
        visibility: Vec<ClaimCheck>,
    ) -> Result<Option<Vec<LeasedMatch>>> {
        let visibility: BTreeMap<_, _> = visibility.into_iter().map(|check| (check.id, check.visible)).collect();
        let tokens = lease_tokens(limit.min(snapshot.state.heads(now).len()))
            .map_err(|_| anyhow::anyhow!("watcher lease entropy unavailable"))?;
        let command = PullWatcherCommand {
            subject: snapshot.subject.as_str().to_owned(),
            action: PullWatcherAction::Claim {
                now,
                limit,
                visibility,
                tokens: tokens.clone(),
            },
        };
        match self.execute(&command, Guard::At(snapshot.revision)).await? {
            Outcome::Applied(state) => Ok(Some(
                tokens
                    .into_iter()
                    .filter_map(|token| {
                        state.leased_match(&token).map(|item| LeasedMatch {
                            id: item.id.clone(),
                            source: item.source.clone(),
                            attempt: item.attempts,
                            lease: token,
                        })
                    })
                    .collect(),
            )),
            Outcome::Rejected(PullWatcherDecideError::NoChanges) => {
                let head = subject_current_position(self.journal.stream(), &snapshot.subject)
                    .await?
                    .map_or(0, StreamPosition::as_u64);
                Ok((head == snapshot.revision).then(Vec::new))
            }
            Outcome::Rejected(_) | Outcome::Conflict => Ok(None),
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
        let command = PullWatcherCommand {
            subject: Self::subject(board, owner)?.as_str().to_owned(),
            action: PullWatcherAction::Ack {
                id: id.to_owned(),
                token: token.to_owned(),
                retry,
                now,
            },
        };
        self.commit(&command)
            .await?
            .map(drop)
            .map_err(PullWatcherError::from_decision)
    }
}
