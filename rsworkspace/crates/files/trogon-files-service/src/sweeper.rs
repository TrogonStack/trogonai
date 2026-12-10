//! The sweeper (ADR#0108, sections 6 and 7): closes attempts no worker will
//! finish and deletes objects no stored outcome names.
//!
//! It keeps a projection of open attempts in the sweep bucket, advanced from a
//! durable cursor, so no pass rescans the event stream. Every candidate the
//! projection yields is confirmed against the import's own stream before the
//! sweeper acts, and the Files module checks the command again. The sweeper
//! only deletes an object when the stream proves its attempt closed without
//! naming it; objects of open or unknown attempts are only reported.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::AckKind;
use async_nats::jetstream::consumer::PullConsumer;
use async_nats::jetstream::kv;
use async_nats::jetstream::object_store::ObjectStore;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use trogon_files_domain::domain::{AbandonmentCause, AttemptNumber, FileImportId};
use trogon_std::time::EpochClock;
use trogonai_proto::convert::datetime_from_timestamp;
use trogonai_proto::files::imports::{AttemptOutcomeKind, state_v1alpha1 as state};

use crate::client::{CommandOutcome, FilesClient};
use crate::constants::{SWEEP_CURSOR_KEY, SWEEP_OPEN_KEY_PREFIX, WORKER_ACTIVITY_WINDOW};
use crate::lifecycle::AttemptEvent;
use crate::reader::{FileImportReader, ReadImportError};
use crate::redelivery::RedeliveryPolicy;
use crate::wire;

/// Most events one projection pass folds.
pub const PROJECTION_BATCH: u64 = 1_000;

/// How long a failed advisory waits before the sweeper looks at it again.
pub const ADVISORY_RETRY: Duration = Duration::from_secs(10);

/// One open attempt in the projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenAttempt {
    pub file_import_id: String,
    pub attempt: u32,
    /// Sequence of the event that opened the attempt.
    pub opened_seq: u64,
    /// When the event that opened the attempt was stored.
    pub opened_at: DateTime<Utc>,
    pub deadline: Option<DateTime<Utc>>,
}

/// When the unstarted backstop first saw the worker consumer pass an
/// attempt's opening event, and which incarnation of the consumer it saw.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnstartedObservation {
    pub first_passed_at: DateTime<Utc>,
    pub consumer_created: DateTime<Utc>,
}

/// The body JetStream publishes on a max-deliveries advisory.
#[derive(Debug, Clone, Deserialize)]
pub struct MaxDeliveriesAdvisory {
    pub stream: String,
    pub consumer: String,
    pub stream_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvisoryOutcome {
    /// The event opens no attempt, or the attempt is already closed.
    Ignored,
    /// The attempt was started and its deadline is still ahead; the deadline
    /// pass closes it later.
    Deferred,
    Abandoned(AbandonmentCause),
    /// The Files module refused the abandonment with this code.
    Refused(String),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SweepReport {
    pub projected: u64,
    pub abandoned: Vec<(String, u32, AbandonmentCause)>,
    pub deleted_objects: Vec<String>,
    /// Objects of attempts the stream does not show closed.
    pub retained_objects: Vec<String>,
    /// Attempts still queued behind the worker consumer past the budget.
    pub queued_too_long: Vec<(String, u32)>,
}

#[derive(Debug, thiserror::Error)]
pub enum SweepError {
    #[error("failed to read the event stream: {0}")]
    Events(String),
    #[error("failed to use the sweep buckets: {0}")]
    Bucket(String),
    #[error("failed to read the worker consumer: {0}")]
    Consumer(String),
    #[error("failed to read the object bucket: {0}")]
    Objects(String),
    #[error(transparent)]
    Read(#[from] ReadImportError),
    #[error("files command failed: {0}")]
    Command(String),
    #[error("malformed sweep entry '{key}': {reason}")]
    Entry { key: String, reason: String },
}

pub struct Sweeper<C> {
    client: FilesClient,
    reader: FileImportReader,
    worker: PullConsumer,
    sweep: kv::Store,
    unstarted: kv::Store,
    objects: ObjectStore,
    policy: RedeliveryPolicy,
    clock: C,
}

/// What one import's stream says about one of its attempts.
enum AttemptView {
    Unknown,
    Open { deadline: Option<DateTime<Utc>> },
    Closed { stored_ref: Option<String> },
}

impl<C: EpochClock> Sweeper<C> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: FilesClient,
        reader: FileImportReader,
        worker: PullConsumer,
        sweep: kv::Store,
        unstarted: kv::Store,
        objects: ObjectStore,
        policy: RedeliveryPolicy,
        clock: C,
    ) -> Self {
        Self {
            client,
            reader,
            worker,
            sweep,
            unstarted,
            objects,
            policy,
            clock,
        }
    }

    /// One full pass: project new events, abandon overdue attempts, run the
    /// unstarted backstop and sweep orphaned objects.
    pub async fn tick(&self) -> Result<SweepReport, SweepError> {
        let mut report = SweepReport {
            projected: self.project().await?,
            ..SweepReport::default()
        };
        let open = self.open_attempts().await?;
        self.abandon_overdue(&open, &mut report).await?;
        self.backstop(&open, &mut report).await?;
        self.sweep_objects(&mut report).await?;
        Ok(report)
    }

    /// Folds events after the cursor into the open-attempts set.
    pub async fn project(&self) -> Result<u64, SweepError> {
        let cursor = self.cursor().await?;
        let mut events = self.reader.events_stream().clone();
        let last = events
            .info()
            .await
            .map_err(|error| SweepError::Events(error.to_string()))?
            .state
            .last_sequence;
        let end = last.min(cursor.saturating_add(PROJECTION_BATCH));
        let mut projected = 0;
        for sequence in cursor.saturating_add(1)..=end {
            let message = match events.get_raw_message(sequence).await {
                Ok(message) => message,
                Err(error) if error.kind() == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound => {
                    continue;
                }
                Err(error) => return Err(SweepError::Events(error.to_string())),
            };
            let Ok(file_import_id) = self.reader.subjects().file_import_id(message.subject.as_str()) else {
                continue;
            };
            let opened_at = DateTime::<Utc>::from(std::time::SystemTime::from(message.time));
            match AttemptEvent::read(Some(&message.headers), &message.payload) {
                Ok(AttemptEvent::Opened(attempt)) => {
                    let open = OpenAttempt {
                        file_import_id: file_import_id.as_str().to_owned(),
                        attempt: attempt.get(),
                        opened_seq: sequence,
                        opened_at,
                        deadline: None,
                    };
                    self.put_open(&open).await?;
                }
                Ok(AttemptEvent::Started { attempt, deadline }) => {
                    if let Some(mut open) = self.open_attempt(&file_import_id, attempt).await? {
                        open.deadline = Some(deadline);
                        self.put_open(&open).await?;
                    }
                }
                Ok(AttemptEvent::Closed(attempt)) => self.forget(&file_import_id, attempt).await?,
                Ok(AttemptEvent::Other) => {}
                Err(error) => tracing::warn!(sequence, %error, "sweeper skipped an unreadable event"),
            }
            projected += 1;
        }
        if end > cursor {
            self.sweep
                .put(SWEEP_CURSOR_KEY, Bytes::from(end.to_string()))
                .await
                .map_err(|error| SweepError::Bucket(error.to_string()))?;
        }
        Ok(projected)
    }

    /// Handles one max-deliveries advisory of the worker consumer. An
    /// unstarted attempt is abandoned as `DELIVERIES_EXHAUSTED`, a started one
    /// past its deadline as `DEADLINE_PASSED`.
    pub async fn handle_advisory(&self, payload: &[u8]) -> Result<AdvisoryOutcome, SweepError> {
        let advisory: MaxDeliveriesAdvisory = serde_json::from_slice(payload).map_err(|error| SweepError::Entry {
            key: "advisory".to_owned(),
            reason: error.to_string(),
        })?;
        let message = match self.reader.events_stream().get_raw_message(advisory.stream_seq).await {
            Ok(message) => message,
            Err(error) if error.kind() == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound => {
                return Ok(AdvisoryOutcome::Ignored);
            }
            Err(error) => return Err(SweepError::Events(error.to_string())),
        };
        let Ok(AttemptEvent::Opened(attempt)) = AttemptEvent::read(Some(&message.headers), &message.payload) else {
            return Ok(AdvisoryOutcome::Ignored);
        };
        let Ok(file_import_id) = self.reader.subjects().file_import_id(message.subject.as_str()) else {
            return Ok(AdvisoryOutcome::Ignored);
        };
        let now = self.now();
        let cause = match self.attempt_view(&file_import_id, attempt).await? {
            AttemptView::Unknown | AttemptView::Closed { .. } => return Ok(AdvisoryOutcome::Ignored),
            AttemptView::Open { deadline: None } => AbandonmentCause::DeliveriesExhausted,
            AttemptView::Open {
                deadline: Some(deadline),
            } if now > deadline => AbandonmentCause::DeadlinePassed,
            AttemptView::Open { deadline: Some(_) } => return Ok(AdvisoryOutcome::Deferred),
        };
        match self.abandon(&file_import_id, attempt, now, cause).await? {
            CommandOutcome::Accepted { .. } => Ok(AdvisoryOutcome::Abandoned(cause)),
            CommandOutcome::Refused { code, .. } => Ok(AdvisoryOutcome::Refused(code)),
            CommandOutcome::Fault(status) => Err(SweepError::Command(status.message)),
        }
    }

    /// Consumes the advisory stream until `shutdown` resolves. An advisory is
    /// acked only once the Files module accepted or refused its command.
    pub async fn run_advisories(
        self: Arc<Self>,
        consumer: PullConsumer,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), SweepError> {
        let messages = consumer
            .messages()
            .await
            .map_err(|error| SweepError::Consumer(error.to_string()))?;
        messages
            .take_until(shutdown)
            .for_each(|message| {
                let sweeper = Arc::clone(&self);
                async move {
                    let message = match message {
                        Ok(message) => message,
                        Err(error) => {
                            tracing::warn!(%error, "advisory consumer delivered an error");
                            return;
                        }
                    };
                    let ack = match sweeper.handle_advisory(&message.payload).await {
                        Ok(outcome) => {
                            tracing::info!(?outcome, "handled a max-deliveries advisory");
                            AckKind::Ack
                        }
                        Err(error @ SweepError::Entry { .. }) => {
                            tracing::warn!(%error, "dropping an unreadable advisory");
                            AckKind::Term
                        }
                        Err(error) => {
                            tracing::warn!(%error, "advisory will be retried");
                            AckKind::Nak(Some(ADVISORY_RETRY))
                        }
                    };
                    if let Err(error) = message.ack_with(ack).await {
                        tracing::warn!(%error, "failed to settle an advisory");
                    }
                }
            })
            .await;
        Ok(())
    }

    async fn abandon_overdue(&self, open: &[OpenAttempt], report: &mut SweepReport) -> Result<(), SweepError> {
        let now = self.now();
        for candidate in open
            .iter()
            .filter(|open| open.deadline.is_some_and(|deadline| now > deadline))
        {
            let (file_import_id, attempt) = candidate_ids(candidate)?;
            match self.attempt_view(&file_import_id, attempt).await? {
                AttemptView::Open {
                    deadline: Some(deadline),
                } if now > deadline => {}
                AttemptView::Open { .. } => continue,
                AttemptView::Unknown | AttemptView::Closed { .. } => {
                    self.forget(&file_import_id, attempt).await?;
                    continue;
                }
            }
            self.settle(&file_import_id, attempt, now, AbandonmentCause::DeadlinePassed, report)
                .await;
        }
        Ok(())
    }

    /// The unstarted backstop: an attempt whose opening event the worker
    /// consumer passed a whole budget ago, and that no worker started, ran out
    /// of deliveries even if its advisory was lost.
    async fn backstop(&self, open: &[OpenAttempt], report: &mut SweepReport) -> Result<(), SweepError> {
        let mut worker = self.worker.clone();
        let info = worker
            .info()
            .await
            .map_err(|error| SweepError::Consumer(error.to_string()))?
            .clone();
        let now = self.now();
        let consumer_created = DateTime::<Utc>::from(std::time::SystemTime::from(info.created));
        let passed_seq = info.delivered.stream_sequence;
        let active = info.num_waiting > 0
            || info.delivered.last_active.is_some_and(|last| {
                let last = DateTime::<Utc>::from(std::time::SystemTime::from(last));
                now.signed_duration_since(last).to_std().unwrap_or_default() <= WORKER_ACTIVITY_WINDOW
            });
        let budget = self.policy.budget().as_duration();
        for candidate in open.iter().filter(|open| open.deadline.is_none()) {
            let key = format!("{}.{}", candidate.file_import_id, candidate.attempt);
            let observation = self
                .unstarted
                .entry(key.as_str())
                .await
                .map_err(|error| SweepError::Bucket(error.to_string()))?
                .filter(|entry| entry.operation == kv::Operation::Put);
            if passed_seq < candidate.opened_seq {
                if let Some(entry) = observation {
                    self.invalidate(&key, entry.revision).await?;
                }
                if elapsed(candidate.opened_at, now) > budget {
                    tracing::warn!(
                        file_import_id = %candidate.file_import_id,
                        attempt = candidate.attempt,
                        "attempt is still queued behind the worker consumer"
                    );
                    report
                        .queued_too_long
                        .push((candidate.file_import_id.clone(), candidate.attempt));
                }
                continue;
            }
            let Some(entry) = observation else {
                let observed = UnstartedObservation {
                    first_passed_at: now,
                    consumer_created,
                };
                if let Err(error) = self.unstarted.create(key.as_str(), encode(&observed)?).await
                    && error.kind() != kv::CreateErrorKind::AlreadyExists
                {
                    return Err(SweepError::Bucket(error.to_string()));
                }
                continue;
            };
            let observed: UnstartedObservation = decode(&key, &entry.value)?;
            if observed.consumer_created != consumer_created {
                let replacement = UnstartedObservation {
                    first_passed_at: now,
                    consumer_created,
                };
                if let Err(error) = self
                    .unstarted
                    .update(key.as_str(), encode(&replacement)?, entry.revision)
                    .await
                {
                    tracing::debug!(%error, key, "another sweeper replaced the observation first");
                }
                continue;
            }
            if elapsed(observed.first_passed_at, now) <= budget {
                continue;
            }
            if !active {
                tracing::info!(
                    key,
                    "deferring the unstarted backstop: the worker consumer shows no pull activity"
                );
                continue;
            }
            let (file_import_id, attempt) = candidate_ids(candidate)?;
            match self.attempt_view(&file_import_id, attempt).await? {
                AttemptView::Open { deadline: None } => {}
                AttemptView::Open { .. } => continue,
                AttemptView::Unknown | AttemptView::Closed { .. } => {
                    self.forget(&file_import_id, attempt).await?;
                    continue;
                }
            }
            self.settle(
                &file_import_id,
                attempt,
                now,
                AbandonmentCause::DeliveriesExhausted,
                report,
            )
            .await;
        }
        Ok(())
    }

    /// Deletes every object whose attempt the stream shows closed without
    /// naming it. Objects of open or unknown attempts stay and are reported.
    pub async fn sweep_objects(&self, report: &mut SweepReport) -> Result<(), SweepError> {
        let mut objects = self
            .objects
            .list()
            .await
            .map_err(|error| SweepError::Objects(error.to_string()))?;
        let mut names = Vec::new();
        while let Some(object) = objects.next().await {
            let object = object.map_err(|error| SweepError::Objects(error.to_string()))?;
            if !object.deleted {
                names.push(object.name);
            }
        }
        let mut views: HashMap<(String, u32), AttemptView> = HashMap::new();
        for name in names {
            let Some((file_import_id, attempt)) = object_attempt(&name) else {
                report.retained_objects.push(name);
                continue;
            };
            let key = (file_import_id.as_str().to_owned(), attempt.get());
            if !views.contains_key(&key) {
                let view = self.attempt_view(&file_import_id, attempt).await?;
                views.insert(key.clone(), view);
            }
            let orphaned = matches!(
                views.get(&key),
                Some(AttemptView::Closed { stored_ref }) if stored_ref.as_deref() != Some(name.as_str())
            );
            if !orphaned {
                if !matches!(views.get(&key), Some(AttemptView::Closed { .. })) {
                    report.retained_objects.push(name);
                }
                continue;
            }
            self.objects
                .delete(name.as_str())
                .await
                .map_err(|error| SweepError::Objects(error.to_string()))?;
            tracing::info!(object = %name, "deleted an object its closed attempt never recorded");
            report.deleted_objects.push(name);
        }
        Ok(())
    }

    async fn settle(
        &self,
        file_import_id: &FileImportId,
        attempt: AttemptNumber,
        now: DateTime<Utc>,
        cause: AbandonmentCause,
        report: &mut SweepReport,
    ) {
        match self.abandon(file_import_id, attempt, now, cause).await {
            Ok(CommandOutcome::Accepted { .. }) => {
                report
                    .abandoned
                    .push((file_import_id.as_str().to_owned(), attempt.get(), cause));
            }
            Ok(CommandOutcome::Refused { code, message }) => {
                tracing::info!(%code, %message, "files module refused an abandonment");
            }
            Ok(CommandOutcome::Fault(status)) => {
                tracing::warn!(message = %status.message, "abandonment faulted; the next pass retries it");
            }
            Err(error) => tracing::warn!(%error, "abandonment failed; the next pass retries it"),
        }
    }

    async fn abandon(
        &self,
        file_import_id: &FileImportId,
        attempt: AttemptNumber,
        now: DateTime<Utc>,
        cause: AbandonmentCause,
    ) -> Result<CommandOutcome, SweepError> {
        let command = wire::abandon_attempt(file_import_id, attempt, now, cause);
        self.client
            .send(&command)
            .await
            .map_err(|error| SweepError::Command(error.to_string()))
    }

    async fn attempt_view(
        &self,
        file_import_id: &FileImportId,
        attempt: AttemptNumber,
    ) -> Result<AttemptView, SweepError> {
        let loaded = self.reader.load(file_import_id).await?;
        Ok(view_of(&loaded.state, attempt))
    }

    async fn cursor(&self) -> Result<u64, SweepError> {
        let entry = self
            .sweep
            .get(SWEEP_CURSOR_KEY)
            .await
            .map_err(|error| SweepError::Bucket(error.to_string()))?;
        entry.map_or(Ok(0), |value| {
            std::str::from_utf8(&value)
                .ok()
                .and_then(|text| text.parse().ok())
                .ok_or_else(|| SweepError::Entry {
                    key: SWEEP_CURSOR_KEY.to_owned(),
                    reason: "cursor is not a sequence".to_owned(),
                })
        })
    }

    /// Every attempt the projection holds open.
    pub async fn open_attempts(&self) -> Result<Vec<OpenAttempt>, SweepError> {
        let mut keys = self
            .sweep
            .keys()
            .await
            .map_err(|error| SweepError::Bucket(error.to_string()))?;
        let prefix = format!("{SWEEP_OPEN_KEY_PREFIX}.");
        let mut open = Vec::new();
        while let Some(key) = keys.next().await {
            let key = key.map_err(|error| SweepError::Bucket(error.to_string()))?;
            if !key.starts_with(&prefix) {
                continue;
            }
            let value = self
                .sweep
                .get(key.as_str())
                .await
                .map_err(|error| SweepError::Bucket(error.to_string()))?;
            if let Some(value) = value {
                open.push(decode(&key, &value)?);
            }
        }
        Ok(open)
    }

    async fn open_attempt(
        &self,
        file_import_id: &FileImportId,
        attempt: AttemptNumber,
    ) -> Result<Option<OpenAttempt>, SweepError> {
        let key = open_key(file_import_id.as_str(), attempt.get());
        let value = self
            .sweep
            .get(key.as_str())
            .await
            .map_err(|error| SweepError::Bucket(error.to_string()))?;
        value.map(|value| decode(&key, &value)).transpose()
    }

    async fn put_open(&self, open: &OpenAttempt) -> Result<(), SweepError> {
        self.sweep
            .put(open_key(&open.file_import_id, open.attempt), encode(open)?)
            .await
            .map_err(|error| SweepError::Bucket(error.to_string()))?;
        Ok(())
    }

    /// Drops a closed attempt from the projection and the backstop.
    async fn forget(&self, file_import_id: &FileImportId, attempt: AttemptNumber) -> Result<(), SweepError> {
        self.sweep
            .delete(open_key(file_import_id.as_str(), attempt.get()))
            .await
            .map_err(|error| SweepError::Bucket(error.to_string()))?;
        self.unstarted
            .delete(format!("{file_import_id}.{}", attempt.get()))
            .await
            .map_err(|error| SweepError::Bucket(error.to_string()))?;
        Ok(())
    }

    async fn invalidate(&self, key: &str, revision: u64) -> Result<(), SweepError> {
        if let Err(error) = self.unstarted.delete_expect_revision(key, Some(revision)).await {
            tracing::debug!(%error, key, "observation changed before it could be invalidated");
        }
        Ok(())
    }

    fn now(&self) -> DateTime<Utc> {
        DateTime::<Utc>::from(self.clock.system_time())
    }
}

fn view_of(import: &state::State, attempt: AttemptNumber) -> AttemptView {
    let Some(recorded) = import.attempts.iter().find(|known| known.number == attempt.get()) else {
        return AttemptView::Unknown;
    };
    match recorded.outcome.as_option().and_then(|outcome| outcome.kind.as_ref()) {
        Some(AttemptOutcomeKind::Stored(stored)) => AttemptView::Closed {
            stored_ref: stored
                .claim_check
                .as_option()
                .and_then(|claim| claim.storage_ref.as_option())
                .map(|locator| locator.value.clone()),
        },
        Some(AttemptOutcomeKind::Failed(_)) => AttemptView::Closed { stored_ref: None },
        None => AttemptView::Open {
            deadline: recorded
                .started_at
                .is_set()
                .then(|| recorded.attempt_deadline.as_option())
                .flatten()
                .and_then(|deadline| datetime_from_timestamp(deadline).ok()),
        },
    }
}

/// The import and attempt an object name `imports/{id}/{attempt}/{nonce}`
/// belongs to.
fn object_attempt(name: &str) -> Option<(FileImportId, AttemptNumber)> {
    let mut parts = name.split('/');
    let (Some("imports"), Some(id), Some(attempt), Some(nonce), None) =
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if nonce.is_empty() {
        return None;
    }
    let file_import_id = FileImportId::parse(id).ok()?;
    let attempt = AttemptNumber::new(attempt.parse().ok()?).ok()?;
    Some((file_import_id, attempt))
}

fn candidate_ids(open: &OpenAttempt) -> Result<(FileImportId, AttemptNumber), SweepError> {
    let malformed = |reason: String| SweepError::Entry {
        key: open_key(&open.file_import_id, open.attempt),
        reason,
    };
    let file_import_id = FileImportId::parse(&open.file_import_id).map_err(|error| malformed(error.to_string()))?;
    let attempt = AttemptNumber::new(open.attempt).map_err(|error| malformed(error.to_string()))?;
    Ok((file_import_id, attempt))
}

fn open_key(file_import_id: &str, attempt: u32) -> String {
    format!("{SWEEP_OPEN_KEY_PREFIX}.{file_import_id}.{attempt}")
}

fn elapsed(since: DateTime<Utc>, now: DateTime<Utc>) -> Duration {
    now.signed_duration_since(since).to_std().unwrap_or_default()
}

fn encode<T: Serialize>(value: &T) -> Result<Bytes, SweepError> {
    serde_json::to_vec(value)
        .map(Bytes::from)
        .map_err(|error| SweepError::Bucket(error.to_string()))
}

fn decode<T: for<'de> Deserialize<'de>>(key: &str, value: &[u8]) -> Result<T, SweepError> {
    serde_json::from_slice(value).map_err(|error| SweepError::Entry {
        key: key.to_owned(),
        reason: error.to_string(),
    })
}

#[cfg(test)]
mod tests;
