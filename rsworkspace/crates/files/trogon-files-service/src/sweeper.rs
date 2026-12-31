//! The sweeper (ADR#0108, sections 6 and 7): closes attempts no worker will
//! finish and deletes objects no stored outcome names.
//!
//! It keeps a projection of open attempts in the sweep bucket, advanced from a
//! durable cursor, so no pass rescans the event stream. Every candidate the
//! projection yields is confirmed against the import's own stream before the
//! sweeper acts, and the Files module checks the command again. The sweeper
//! only deletes an object when the stream proves its attempt closed without
//! naming it; objects of open or unknown attempts are only reported.
//!
//! Projection rows only move forward: an opening event creates its row and
//! never overwrites one, a start only adds the deadline through the row's
//! revision, and the cursor advances through its own revision, so a sweeper
//! replaying old events cannot undo what another one projected. One import
//! whose stream cannot be folded is reported and skipped; only a failing
//! store stops the pass.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::AckKind;
use async_nats::jetstream::consumer::PullConsumer;
use async_nats::jetstream::kv;
use async_nats::jetstream::object_store::{ObjectInfo, ObjectStore};
use async_nats::jetstream::stream;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use trogon_files_domain::domain::{AbandonmentCause, AttemptNumber, FileImportId};
use trogon_std::time::EpochClock;
use trogonai_base_proto::convert::datetime_from_timestamp;
use trogonai_files_proto::imports::{AttemptOutcomeKind, state_v1alpha1 as state};

use crate::client::{CommandOutcome, FilesClient};
use crate::constants::{
    ADVISORY_RETRY, FILES_EVENTS_STREAM, FILES_OBJECT_BUCKET, FILES_WORKER_CONSUMER, OBJECT_SUBJECT_PREFIX,
    PROJECTION_BATCH, PROJECTION_ROW_RETRIES, SWEEP_CURSOR_KEY, SWEEP_OPEN_KEY_PREFIX,
};
use crate::last_delivery::{self, ConsumerIncarnation, RecordedLastDelivery};
use crate::lifecycle::AttemptEvent;
use crate::reader::{FileImportReader, ReadImportError};
use crate::redelivery::RedeliveryPolicy;
use crate::topology::SweeperTopology;
use crate::wire;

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

/// A projection row with the revision it was read at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRow {
    pub open: OpenAttempt,
    pub revision: u64,
}

/// The body JetStream publishes on a max-deliveries advisory.
#[derive(Debug, Clone, Deserialize)]
pub struct MaxDeliveriesAdvisory {
    /// When the server raised the advisory.
    pub timestamp: DateTime<Utc>,
    pub stream: String,
    pub consumer: String,
    pub stream_seq: u64,
    /// How many deliveries the message had used up.
    pub deliveries: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvisoryOutcome {
    /// The event opens no attempt, or the attempt is already closed.
    Ignored,
    /// The advisory names a worker consumer that was since replaced or
    /// given more deliveries, which still delivers the event.
    Stale,
    /// The attempt was started and its deadline is still ahead; the deadline
    /// pass closes it later.
    Deferred,
    Abandoned(AbandonmentCause),
    /// The Files module refused the abandonment with this code.
    Refused(String),
    /// The import's subject cannot be read by any version; no redelivery
    /// changes that.
    Unreadable(String),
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
    /// Attempts the worker consumer passed that are unstarted past the
    /// budget with no last-delivery record: a worker died holding their last
    /// delivery, or no worker pulled since. JetStream raises their advisory
    /// once a worker pulls again; until then they need an operator.
    pub unrecorded: Vec<(String, u32)>,
    /// Attempts unstarted past the budget whose last-delivery record was
    /// written under a lower `max_deliver` than the worker consumer has now.
    /// Raising the limit in place never redelivers an exhausted message, so
    /// if its advisory was lost they need an operator.
    pub stale_limit: Vec<(String, u32)>,
    /// Imports whose stream or projection row cannot be read, skipped.
    pub unreadable: Vec<String>,
    /// Chunk sets no live object names, purged from the object bucket.
    pub purged_chunks: Vec<String>,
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
    last_deliveries: kv::Store,
    objects: ObjectStore,
    object_stream: stream::Stream,
    policy: RedeliveryPolicy,
    clock: C,
}

/// What an attempt's last-delivery record shows the backstop.
enum LastDeliveryEvidence {
    /// No record the current worker consumer could have written.
    Missing,
    /// A record written under a lower `max_deliver` than the consumer has
    /// now, kept but not acted on.
    BelowLimit { delivered: u64, max_deliver: Option<u64> },
    /// The current worker consumer has no delivery of the attempt left.
    Exhausted(RecordedLastDelivery),
}

/// Why no last-delivery record explains a row past the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EvidenceGap {
    /// The worker consumer has not delivered the opening event yet.
    Queued,
    /// The opening event was delivered, but no record was written.
    Unrecorded,
    /// The record was written under a lower `max_deliver`.
    BelowLimit { delivered: u64, max_deliver: Option<u64> },
}

/// The worker consumer as the backstop reads it.
struct WorkerConsumer {
    incarnation: ConsumerIncarnation,
    /// `None` when the consumer delivers without limit.
    max_deliver: Option<u64>,
    /// The stream sequence of the last event the consumer delivered.
    passed_seq: u64,
    /// The consumer sequence of the last delivery the consumer made.
    delivered_seq: u64,
}

impl WorkerConsumer {
    /// Whether evidence reported at `at` predates this consumer, and so
    /// belongs to a consumer it replaced.
    fn predates(&self, at: DateTime<Utc>) -> bool {
        at < self.incarnation.created()
    }

    /// Whether this consumer never made the delivery with `consumer_seq`.
    fn never_delivered(&self, consumer_seq: u64) -> bool {
        consumer_seq > self.delivered_seq
    }

    /// Whether `delivered` deliveries use up every delivery this consumer
    /// has now.
    fn exhausted_by(&self, delivered: u64) -> bool {
        self.max_deliver.is_some_and(|max_deliver| delivered >= max_deliver)
    }
}

/// The object bucket's newest metadata, deleted objects included.
struct ObjectListing {
    names: Vec<String>,
    live: HashSet<String>,
    tombstoned: HashSet<String>,
    /// Whether every metadata entry could be read.
    complete: bool,
}

impl Default for ObjectListing {
    fn default() -> Self {
        Self {
            names: Vec::new(),
            live: HashSet::new(),
            tombstoned: HashSet::new(),
            complete: true,
        }
    }
}

/// What one import's stream says about one of its attempts.
enum AttemptView {
    Unknown,
    /// The stream cannot be folded; the import is skipped this pass.
    Unreadable,
    Open {
        deadline: Option<DateTime<Utc>>,
    },
    Closed {
        stored_ref: Option<String>,
    },
}

impl<C: EpochClock> Sweeper<C> {
    pub fn new(
        client: FilesClient,
        reader: FileImportReader,
        topology: &SweeperTopology,
        objects: ObjectStore,
        policy: RedeliveryPolicy,
        clock: C,
    ) -> Self {
        Self {
            client,
            reader,
            worker: topology.worker.clone(),
            sweep: topology.sweep.clone(),
            last_deliveries: topology.last_deliveries.clone(),
            objects,
            object_stream: topology.object_stream.clone(),
            policy,
            clock,
        }
    }

    /// One full pass: project new events, abandon overdue attempts, run the
    /// last delivery backstop and sweep orphaned objects.
    pub async fn tick(&self) -> Result<SweepReport, SweepError> {
        let mut report = SweepReport {
            projected: self.project().await?,
            ..SweepReport::default()
        };
        let open = self.open_attempts(&mut report).await?;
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
        let end = last.min(cursor.sequence.saturating_add(PROJECTION_BATCH));
        let mut projected = 0;
        for sequence in cursor.sequence.saturating_add(1)..=end {
            if self.fold(sequence).await? {
                projected += 1;
            }
        }
        if end > cursor.sequence {
            let value = Bytes::from(end.to_string());
            let committed = match cursor.revision {
                Some(revision) => self
                    .sweep
                    .update(SWEEP_CURSOR_KEY, value, revision)
                    .await
                    .map(|_| ())
                    .map_err(|error| {
                        (
                            error.kind() == kv::UpdateErrorKind::WrongLastRevision,
                            error.to_string(),
                        )
                    }),
                None => self
                    .sweep
                    .create(SWEEP_CURSOR_KEY, value)
                    .await
                    .map(|_| ())
                    .map_err(|error| (error.kind() == kv::CreateErrorKind::AlreadyExists, error.to_string())),
            };
            match committed {
                Ok(()) => {}
                Err((true, error)) => {
                    tracing::info!(%error, "another sweeper moved the cursor first; its projection stands");
                }
                Err((false, error)) => return Err(SweepError::Bucket(error)),
            }
        }
        Ok(projected)
    }

    /// Folds the event at `sequence` into the projection, and says whether
    /// it was a `FileImport` event. Folding an event again, or after newer
    /// ones, never undoes what they projected.
    pub async fn fold(&self, sequence: u64) -> Result<bool, SweepError> {
        let message = match self.reader.events_stream().get_raw_message(sequence).await {
            Ok(message) => message,
            Err(error) if error.kind() == stream::RawMessageErrorKind::NoMessageFound => return Ok(false),
            Err(error) => return Err(SweepError::Events(error.to_string())),
        };
        let Ok(file_import_id) = self.reader.subjects().file_import_id(message.subject.as_str()) else {
            return Ok(false);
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
                self.create_open(&open).await?;
            }
            Ok(AttemptEvent::Started { attempt, deadline }) => {
                let base = OpenAttempt {
                    file_import_id: file_import_id.as_str().to_owned(),
                    attempt: attempt.get(),
                    opened_seq: sequence,
                    opened_at,
                    deadline: None,
                };
                self.set_deadline(&base, deadline).await?;
            }
            Ok(AttemptEvent::Closed(attempt)) => {
                let key = open_key(file_import_id.as_str(), attempt.get());
                let revision = self.live_entry(&self.sweep, &key).await?.map(|entry| entry.revision);
                self.forget(&file_import_id, attempt, revision).await?;
            }
            Ok(AttemptEvent::Other) => {}
            Err(error) => tracing::warn!(sequence, %error, "sweeper skipped an unreadable event"),
        }
        Ok(true)
    }

    /// Handles one max-deliveries advisory of the worker consumer. An
    /// unstarted attempt is abandoned as `DELIVERIES_EXHAUSTED`, a started one
    /// past its deadline as `DEADLINE_PASSED`. The advisory stream outlives
    /// consumers, so an advisory raised before the current worker consumer
    /// was created is stale: that consumer still delivers the event. One
    /// raised under a lower `max_deliver` than the consumer has now is not:
    /// raising the limit in place never redelivers an exhausted message.
    pub async fn handle_advisory(&self, payload: &[u8]) -> Result<AdvisoryOutcome, SweepError> {
        let advisory: MaxDeliveriesAdvisory = serde_json::from_slice(payload).map_err(|error| SweepError::Entry {
            key: "advisory".to_owned(),
            reason: error.to_string(),
        })?;
        let consumer = self.worker_consumer().await?;
        if advisory.stream != FILES_EVENTS_STREAM
            || advisory.consumer != FILES_WORKER_CONSUMER
            || consumer.predates(advisory.timestamp)
        {
            return Ok(AdvisoryOutcome::Stale);
        }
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
        // Only an import subject no version can read is acked away. A store
        // failure may pass and a newer sweeper may fold a stream this one
        // cannot, so the advisory is retried, within its own `max_deliver`.
        let view = match self.reader.load(&file_import_id).await {
            Ok(loaded) => view_of(&loaded.state, attempt),
            Err(error) if error.is_permanent() => {
                return Ok(AdvisoryOutcome::Unreadable(file_import_id.as_str().to_owned()));
            }
            Err(error) => return Err(SweepError::Read(error)),
        };
        let now = self.now();
        let cause = match view {
            AttemptView::Unknown | AttemptView::Closed { .. } => return Ok(AdvisoryOutcome::Ignored),
            AttemptView::Unreadable => {
                return Ok(AdvisoryOutcome::Unreadable(file_import_id.as_str().to_owned()));
            }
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

    async fn abandon_overdue(&self, open: &[OpenRow], report: &mut SweepReport) -> Result<(), SweepError> {
        let now = self.now();
        for row in open
            .iter()
            .filter(|row| row.open.deadline.is_some_and(|deadline| now > deadline))
        {
            let Some((file_import_id, attempt)) = candidate_ids(&row.open, report) else {
                continue;
            };
            match self.attempt_view(&file_import_id, attempt).await? {
                AttemptView::Open {
                    deadline: Some(deadline),
                } if now > deadline => {}
                AttemptView::Open { .. } => continue,
                AttemptView::Unreadable => {
                    report.unreadable.push(row.open.file_import_id.clone());
                    continue;
                }
                AttemptView::Unknown | AttemptView::Closed { .. } => {
                    self.forget(&file_import_id, attempt, Some(row.revision)).await?;
                    continue;
                }
            }
            self.settle(&file_import_id, attempt, now, AbandonmentCause::DeadlinePassed, report)
                .await;
        }
        Ok(())
    }

    /// The last delivery backstop: an attempt the worker took the last
    /// delivery of, whose ack wait ran out with the attempt still unstarted,
    /// ran out of deliveries even if its advisory was lost or no worker is
    /// left to pull. The evidence is the worker's last-delivery record, so
    /// the backstop fires whether or not a worker still runs.
    ///
    /// A row past the budget with no record is checked against its stream:
    /// a sweeper replaying old events can recreate the row of an attempt
    /// that already closed, and only the stream tells.
    async fn backstop(&self, open: &[OpenRow], report: &mut SweepReport) -> Result<(), SweepError> {
        let consumer = self.worker_consumer().await?;
        let now = self.now();
        let passed_seq = consumer.passed_seq;
        let budget = self.policy.budget().as_duration();
        let settle_window = self.policy.ack_wait().saturating_add(self.policy.margin());
        for row in open.iter().filter(|row| row.open.deadline.is_none()) {
            let candidate = &row.open;
            let queued = passed_seq < candidate.opened_seq;
            let evidence = if queued {
                LastDeliveryEvidence::Missing
            } else {
                self.last_delivery(candidate, &consumer).await?
            };
            let recorded = match evidence {
                LastDeliveryEvidence::Exhausted(recorded) => recorded,
                LastDeliveryEvidence::BelowLimit { delivered, max_deliver } => {
                    if elapsed(candidate.opened_at, now) > budget {
                        let gap = EvidenceGap::BelowLimit { delivered, max_deliver };
                        self.reconcile_unrecorded(row, gap, report).await?;
                    }
                    continue;
                }
                LastDeliveryEvidence::Missing => {
                    if elapsed(candidate.opened_at, now) > budget {
                        let gap = if queued {
                            EvidenceGap::Queued
                        } else {
                            EvidenceGap::Unrecorded
                        };
                        self.reconcile_unrecorded(row, gap, report).await?;
                    }
                    continue;
                }
            };
            if elapsed(recorded.recorded_at, now) <= settle_window {
                continue;
            }
            let Some((file_import_id, attempt)) = candidate_ids(candidate, report) else {
                continue;
            };
            match self.attempt_view(&file_import_id, attempt).await? {
                AttemptView::Open { deadline: None } => {}
                AttemptView::Open {
                    deadline: Some(deadline),
                } => {
                    self.set_deadline(candidate, deadline).await?;
                    continue;
                }
                AttemptView::Unreadable => {
                    report.unreadable.push(candidate.file_import_id.clone());
                    continue;
                }
                AttemptView::Unknown | AttemptView::Closed { .. } => {
                    self.forget(&file_import_id, attempt, Some(row.revision)).await?;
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

    /// What the last-delivery record of `candidate` shows: whether the
    /// current worker consumer has no delivery of it left. A record a replaced consumer
    /// left is dropped: one older than the current consumer, one naming
    /// another consumer, or one naming a delivery the current consumer never
    /// made. A record written under a
    /// lower `max_deliver` than the consumer has now is kept but not acted
    /// on: if its message is still in flight, the worker overwrites it at
    /// the new last delivery, and if it was exhausted, raising the limit
    /// never redelivers it and its advisory closes the attempt.
    async fn last_delivery(
        &self,
        candidate: &OpenAttempt,
        consumer: &WorkerConsumer,
    ) -> Result<LastDeliveryEvidence, SweepError> {
        let key = last_delivery::key(&candidate.file_import_id, candidate.attempt);
        let Some(entry) = self.live_entry(&self.last_deliveries, &key).await? else {
            return Ok(LastDeliveryEvidence::Missing);
        };
        let recorded = match RecordedLastDelivery::from_entry(&entry) {
            Ok(recorded) => recorded,
            Err(error) => {
                tracing::warn!(%error, key, "dropping a malformed last-delivery record");
                self.invalidate(&key, entry.revision).await;
                return Ok(LastDeliveryEvidence::Missing);
            }
        };
        if consumer.predates(recorded.recorded_at) {
            self.invalidate(&key, entry.revision).await;
            return Ok(LastDeliveryEvidence::Missing);
        }
        // A recreated consumer restarts its sequences at 1, so a sequence
        // alone cannot tell its deliveries from the replaced consumer's. The
        // consumer is read again before dropping the record: a worker of the
        // current consumer may have written it after `consumer` was read.
        let replaced = |live: &WorkerConsumer| {
            live.never_delivered(recorded.record.consumer_seq) || live.incarnation != recorded.record.consumer
        };
        if replaced(consumer) && replaced(&self.worker_consumer().await?) {
            self.invalidate(&key, entry.revision).await;
            return Ok(LastDeliveryEvidence::Missing);
        }
        if !consumer.exhausted_by(recorded.record.delivered) {
            return Ok(LastDeliveryEvidence::BelowLimit {
                delivered: recorded.record.delivered,
                max_deliver: consumer.max_deliver,
            });
        }
        Ok(LastDeliveryEvidence::Exhausted(recorded))
    }

    async fn worker_consumer(&self) -> Result<WorkerConsumer, SweepError> {
        let mut worker = self.worker.clone();
        let info = worker
            .info()
            .await
            .map_err(|error| SweepError::Consumer(error.to_string()))?;
        Ok(WorkerConsumer {
            incarnation: ConsumerIncarnation::of(info),
            max_deliver: u64::try_from(info.config.max_deliver).ok(),
            passed_seq: info.delivered.stream_sequence,
            delivered_seq: info.delivered.consumer_sequence,
        })
    }

    /// Checks a row past the budget that no last-delivery record explains,
    /// and reports it under `gap` if the attempt is still open and unstarted.
    async fn reconcile_unrecorded(
        &self,
        row: &OpenRow,
        gap: EvidenceGap,
        report: &mut SweepReport,
    ) -> Result<(), SweepError> {
        let candidate = &row.open;
        let Some((file_import_id, attempt)) = candidate_ids(candidate, report) else {
            return Ok(());
        };
        match self.attempt_view(&file_import_id, attempt).await? {
            AttemptView::Unknown | AttemptView::Closed { .. } => {
                self.forget(&file_import_id, attempt, Some(row.revision)).await?;
            }
            AttemptView::Open {
                deadline: Some(deadline),
            } => {
                self.set_deadline(candidate, deadline).await?;
            }
            AttemptView::Unreadable => report.unreadable.push(candidate.file_import_id.clone()),
            AttemptView::Open { deadline: None } if gap == EvidenceGap::Queued => {
                tracing::warn!(
                    file_import_id = %candidate.file_import_id,
                    attempt = candidate.attempt,
                    "attempt is still queued behind the worker consumer"
                );
                report
                    .queued_too_long
                    .push((candidate.file_import_id.clone(), candidate.attempt));
            }
            AttemptView::Open { deadline: None } => {
                if let EvidenceGap::BelowLimit { delivered, max_deliver } = gap {
                    tracing::warn!(
                        file_import_id = %candidate.file_import_id,
                        attempt = candidate.attempt,
                        delivered,
                        ?max_deliver,
                        "attempt is unstarted past its budget and its last delivery was recorded under a lower max_deliver"
                    );
                    report
                        .stale_limit
                        .push((candidate.file_import_id.clone(), candidate.attempt));
                    return Ok(());
                }
                tracing::warn!(
                    file_import_id = %candidate.file_import_id,
                    attempt = candidate.attempt,
                    "attempt is unstarted past its budget and no last delivery was recorded"
                );
                report
                    .unrecorded
                    .push((candidate.file_import_id.clone(), candidate.attempt));
            }
        }
        Ok(())
    }

    /// Deletes every object whose attempt the stream shows closed without
    /// naming it, then purges chunks no live object names. Objects of open,
    /// unknown or unreadable attempts stay and are reported.
    pub async fn sweep_objects(&self, report: &mut SweepReport) -> Result<(), SweepError> {
        let scanned_at = self.now();
        let listing = self.list_objects().await?;
        let mut views: HashMap<(String, u32), AttemptView> = HashMap::new();
        for name in listing.names.iter().cloned() {
            let Some((file_import_id, attempt)) = object_attempt(&name) else {
                report.retained_objects.push(name);
                continue;
            };
            let key = (file_import_id.as_str().to_owned(), attempt.get());
            if !views.contains_key(&key) {
                let view = self.attempt_view(&file_import_id, attempt).await?;
                if matches!(view, AttemptView::Unreadable) {
                    report.unreadable.push(key.0.clone());
                }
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
            if let Err(error) = self.objects.delete(name.as_str()).await {
                tracing::warn!(object = %name, %error, "failed to delete an orphaned object; the next pass retries it");
                report.retained_objects.push(name);
                continue;
            }
            tracing::info!(object = %name, "deleted an object its closed attempt never recorded");
            report.deleted_objects.push(name);
        }
        self.sweep_chunks(&listing, scanned_at, report).await
    }

    /// Reads the newest metadata entry of every object, deleted ones
    /// included. The object store's own listing skips deleted objects, so it
    /// cannot show a deletion whose chunk purge failed.
    async fn list_objects(&self) -> Result<ObjectListing, SweepError> {
        let prefix = format!("{OBJECT_SUBJECT_PREFIX}.{FILES_OBJECT_BUCKET}.M.");
        let mut subjects = self
            .object_stream
            .info_with_subjects(format!("{prefix}>"))
            .await
            .map_err(|error| SweepError::Objects(error.to_string()))?;
        let mut meta_subjects = Vec::new();
        while let Some(subject) = subjects.next().await {
            let (subject, _) = subject.map_err(|error| SweepError::Objects(error.to_string()))?;
            meta_subjects.push(subject);
        }
        let mut listing = ObjectListing::default();
        for subject in meta_subjects {
            let message = match self.object_stream.get_last_raw_message_by_subject(&subject).await {
                Ok(message) => message,
                Err(error) if error.kind() == stream::LastRawMessageErrorKind::NoMessageFound => continue,
                Err(error) => {
                    tracing::warn!(%error, %subject, "cannot read object metadata; unnamed chunks wait a pass");
                    listing.complete = false;
                    continue;
                }
            };
            let object = match serde_json::from_slice::<ObjectInfo>(&message.payload) {
                Ok(object) => object,
                Err(error) => {
                    tracing::warn!(%error, %subject, "malformed object metadata; unnamed chunks wait a pass");
                    listing.complete = false;
                    continue;
                }
            };
            if object.deleted {
                listing.tombstoned.insert(object.nuid);
            } else {
                listing.live.insert(object.nuid);
                listing.names.push(object.name);
            }
        }
        Ok(listing)
    }

    /// Purges chunk sets no live object names: those a deletion marked
    /// deleted but failed to purge, at once, and those a put left behind
    /// before publishing its object, once their newest chunk is a whole
    /// delivery budget older than `scanned_at`, when the metadata listing
    /// began, so a put still running keeps its chunks. Only a complete
    /// metadata listing can show a chunk set unnamed, so an unreadable entry
    /// holds the second kind back for the pass, and the metadata is read
    /// again before purging them so a put that published its object after
    /// the first listing keeps its chunks.
    async fn sweep_chunks(
        &self,
        listing: &ObjectListing,
        scanned_at: DateTime<Utc>,
        report: &mut SweepReport,
    ) -> Result<(), SweepError> {
        let prefix = format!("{OBJECT_SUBJECT_PREFIX}.{FILES_OBJECT_BUCKET}.C.");
        let mut subjects = self
            .object_stream
            .info_with_subjects(format!("{prefix}>"))
            .await
            .map_err(|error| SweepError::Objects(error.to_string()))?;
        let mut chunk_sets = Vec::new();
        while let Some(subject) = subjects.next().await {
            let (subject, _) = subject.map_err(|error| SweepError::Objects(error.to_string()))?;
            if let Some(nuid) = subject.strip_prefix(&prefix).map(str::to_owned) {
                chunk_sets.push((subject, nuid));
            }
        }
        let grace = self.policy.budget().as_duration();
        let mut purgeable = Vec::new();
        let mut unnamed = Vec::new();
        for (subject, nuid) in chunk_sets {
            if listing.live.contains(&nuid) {
                continue;
            }
            if listing.tombstoned.contains(&nuid) {
                purgeable.push((subject, nuid));
                continue;
            }
            if !listing.complete {
                continue;
            }
            let newest = match self.object_stream.get_last_raw_message_by_subject(&subject).await {
                Ok(message) => DateTime::<Utc>::from(std::time::SystemTime::from(message.time)),
                Err(error) => {
                    tracing::warn!(%error, %subject, "cannot date a chunk set; the next pass retries it");
                    continue;
                }
            };
            if elapsed(newest, scanned_at) > grace {
                unnamed.push((subject, nuid));
            }
        }
        if !unnamed.is_empty() {
            let again = self.list_objects().await?;
            if again.complete {
                purgeable.extend(unnamed.into_iter().filter(|(_, nuid)| !again.live.contains(nuid)));
            }
        }
        for (subject, nuid) in purgeable {
            if let Err(error) = self.object_stream.purge().filter(&subject).await {
                tracing::warn!(%error, %subject, "failed to purge orphaned chunks; the next pass retries them");
                continue;
            }
            tracing::info!(%nuid, "purged chunks no object names");
            report.purged_chunks.push(nuid);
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

    /// What the import's stream says about the attempt. A stream that cannot
    /// be read for this import alone is [`AttemptView::Unreadable`]; only a
    /// failing store is an error.
    async fn attempt_view(
        &self,
        file_import_id: &FileImportId,
        attempt: AttemptNumber,
    ) -> Result<AttemptView, SweepError> {
        match self.reader.load(file_import_id).await {
            Ok(loaded) => Ok(view_of(&loaded.state, attempt)),
            Err(error @ ReadImportError::Read(_)) => Err(SweepError::Read(error)),
            Err(error) => {
                tracing::warn!(%file_import_id, %error, "skipping an import whose stream cannot be folded");
                Ok(AttemptView::Unreadable)
            }
        }
    }

    async fn cursor(&self) -> Result<Cursor, SweepError> {
        let Some(entry) = self.live_entry(&self.sweep, SWEEP_CURSOR_KEY).await? else {
            return Ok(Cursor {
                sequence: 0,
                revision: None,
            });
        };
        let sequence = std::str::from_utf8(&entry.value)
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| SweepError::Entry {
                key: SWEEP_CURSOR_KEY.to_owned(),
                reason: "cursor is not a sequence".to_owned(),
            })?;
        Ok(Cursor {
            sequence,
            revision: Some(entry.revision),
        })
    }

    /// Every attempt the projection holds open. A row that does not decode
    /// is reported and skipped.
    pub async fn open_attempts(&self, report: &mut SweepReport) -> Result<Vec<OpenRow>, SweepError> {
        let mut keys = self
            .sweep
            .keys()
            .await
            .map_err(|error| SweepError::Bucket(error.to_string()))?;
        let prefix = format!("{SWEEP_OPEN_KEY_PREFIX}.");
        let mut found = Vec::new();
        while let Some(key) = keys.next().await {
            let key = key.map_err(|error| SweepError::Bucket(error.to_string()))?;
            if key.starts_with(&prefix) {
                found.push(key);
            }
        }
        let mut open = Vec::new();
        for key in found {
            let Some(entry) = self.live_entry(&self.sweep, &key).await? else {
                continue;
            };
            match decode::<OpenAttempt>(&key, &entry.value) {
                Ok(row) => open.push(OpenRow {
                    open: row,
                    revision: entry.revision,
                }),
                Err(error) => {
                    tracing::warn!(%error, "skipping a malformed projection row");
                    report.unreadable.push(key);
                }
            }
        }
        Ok(open)
    }

    /// The entry under `key`, unless the key holds none or a deletion.
    async fn live_entry(&self, bucket: &kv::Store, key: &str) -> Result<Option<kv::Entry>, SweepError> {
        let entry = bucket
            .entry(key)
            .await
            .map_err(|error| SweepError::Bucket(error.to_string()))?;
        Ok(entry.filter(|entry| entry.operation == kv::Operation::Put))
    }

    /// Creates the row an opening event projects. An existing row is newer
    /// than the event or equal to it, so it stays.
    async fn create_open(&self, open: &OpenAttempt) -> Result<(), SweepError> {
        match self
            .sweep
            .create(open_key(&open.file_import_id, open.attempt), encode(open)?)
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(SweepError::Bucket(error.to_string())),
        }
    }

    /// Adds a start's deadline to the attempt's row through the row's
    /// revision. A missing row means the attempt is closed or its opening
    /// event is not projected yet; a pass that keeps losing the race leaves
    /// the deadline for the backstop to repair from the stream. A row that
    /// does not decode is rewritten from `base`, the attempt as the caller
    /// knows it, so one corrupt row cannot hold the cursor back: once the
    /// deadline is set, only the ids and the deadline of a row are read.
    async fn set_deadline(&self, base: &OpenAttempt, deadline: DateTime<Utc>) -> Result<(), SweepError> {
        let key = open_key(&base.file_import_id, base.attempt);
        for _ in 0..PROJECTION_ROW_RETRIES {
            let Some(entry) = self.live_entry(&self.sweep, &key).await? else {
                return Ok(());
            };
            let mut open = match decode::<OpenAttempt>(&key, &entry.value) {
                Ok(open) => open,
                Err(error) => {
                    tracing::warn!(%error, "rewriting a malformed projection row from its start");
                    base.clone()
                }
            };
            if open.deadline == Some(deadline) {
                return Ok(());
            }
            open.deadline = Some(deadline);
            match self.sweep.update(key.as_str(), encode(&open)?, entry.revision).await {
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => continue,
                Err(error) => return Err(SweepError::Bucket(error.to_string())),
            }
        }
        tracing::info!(key, "projection row kept changing; a later pass sets its deadline");
        Ok(())
    }

    /// Drops a closed attempt's row and its last-delivery record. The row
    /// is deleted through `revision`, the one the sweeper judged; when it
    /// moved on, the row is read again, since a closed attempt never opens
    /// again and any row it has is stale. A failing store is an error, so
    /// the fold of a closing event is replayed until the row is gone.
    async fn forget(
        &self,
        file_import_id: &FileImportId,
        attempt: AttemptNumber,
        revision: Option<u64>,
    ) -> Result<(), SweepError> {
        let key = open_key(file_import_id.as_str(), attempt.get());
        let mut revision = revision;
        let mut tries = 0;
        while let Some(expected) = revision {
            match self.sweep.delete_expect_revision(key.as_str(), Some(expected)).await {
                Ok(()) => break,
                Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => {
                    tries += 1;
                    if tries >= PROJECTION_ROW_RETRIES {
                        return Err(SweepError::Bucket(format!(
                            "projection row '{key}' kept changing before it could be dropped"
                        )));
                    }
                    revision = self.live_entry(&self.sweep, &key).await?.map(|entry| entry.revision);
                }
                Err(error) => return Err(SweepError::Bucket(error.to_string())),
            }
        }
        last_delivery::clear(&self.last_deliveries, file_import_id.as_str(), attempt.get())
            .await
            .map_err(|error| SweepError::Bucket(error.to_string()))
    }

    async fn invalidate(&self, key: &str, revision: u64) {
        if let Err(error) = self.last_deliveries.delete_expect_revision(key, Some(revision)).await {
            tracing::debug!(%error, key, "last-delivery record changed before it could be dropped");
        }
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

/// The ids of a projection row, or `None` after reporting a row whose ids do
/// not parse.
fn candidate_ids(open: &OpenAttempt, report: &mut SweepReport) -> Option<(FileImportId, AttemptNumber)> {
    let parsed = FileImportId::parse(&open.file_import_id)
        .map_err(|error| error.to_string())
        .and_then(|id| Ok((id, AttemptNumber::new(open.attempt).map_err(|error| error.to_string())?)));
    match parsed {
        Ok(ids) => Some(ids),
        Err(error) => {
            tracing::warn!(%error, key = open_key(&open.file_import_id, open.attempt), "skipping a malformed projection row");
            report.unreadable.push(open.file_import_id.clone());
            None
        }
    }
}

/// The projection cursor and the revision it was read at.
struct Cursor {
    sequence: u64,
    revision: Option<u64>,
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
