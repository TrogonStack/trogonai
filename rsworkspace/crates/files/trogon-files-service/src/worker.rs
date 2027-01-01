//! The import worker (ADR#0108, section 6): for every attempt an event opens,
//! start it, fetch the file, put it in the object store and record the result.
//!
//! A module refusal acks the message, because another delivery would be
//! refused the same way, and so does an import subject no version can read.
//! A host fault, a store error, a transport error, or an event stream or
//! import field this version cannot read naks it with at most the policy's backoff, so the
//! attempt stays inside its budget and a newer worker can still take it
//! during a rollout. The last
//! delivery records the failure before acking, and nothing here deletes an
//! object: an object no stored outcome names is the orphan sweeper's.
//!
//! Fetching and storing must finish [`DELIVERY_RECORD_RESERVE`] before the
//! delivery's ack wait runs out, so the worker settles a delivery before
//! JetStream hands it to another worker. A delivery still running at the ack
//! wait is dropped unsettled; JetStream redelivers it.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_nats::HeaderMap;
use async_nats::jetstream::AckKind;
use async_nats::jetstream::consumer::PullConsumer;
use async_nats::jetstream::kv;
use async_nats::jetstream::object_store::ObjectStore;
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use sha2::{Digest as _, Sha256};
use tokio::time::Instant;
use trogon_files_domain::domain::{
    AttemptNumber, ClaimCheck, ConnectionResourceName, DeclaredFile, DeliveryNonce, FetchFailureReason, FileImportId,
    ProviderFileRef, ProviderLocation, RecordableFailureReason, Sha256Digest, StorageLocator,
};
use trogon_std::time::EpochClock;
use trogonai_base_proto::convert::datetime_from_timestamp;
use trogonai_files_proto::imports::state_v1alpha1 as state;

use crate::client::{ClientError, CommandOutcome, FilesClient};
use crate::constants::{DELIVERY_RECORD_RESERVE, FETCH_CAP};
use crate::fetcher::{FetchError, FetchRequest, FetchedFile, Fetcher};
use crate::last_delivery::{self, ConsumerIncarnation, LastDelivery};
use crate::lifecycle::AttemptEvent;
use crate::reader::FileImportReader;
use crate::redelivery::RedeliveryPolicy;
use crate::subjects::FileImportSubjects;
use crate::wire::{self, WireCommand};

/// What the worker does with one delivery.
#[derive(Debug, Clone, PartialEq)]
pub enum Disposition {
    Ack(Handled),
    Nak { delay: Duration, cause: String },
}

/// Why a delivery was acked.
#[derive(Debug, Clone, PartialEq)]
pub enum Handled {
    /// The event opens no attempt.
    Ignored,
    /// The event or the stream it belongs to cannot be read; no redelivery
    /// changes that.
    Unreadable(String),
    /// The attempt already has a result.
    AttemptClosed,
    /// The attempt is past its deadline; the sweeper abandons it.
    PastDeadline,
    Stored(ClaimCheck),
    Failed(FetchFailureReason),
    /// The Files module refused a command with this code.
    Refused(String),
}

pub struct ImportWorker<F, C> {
    client: FilesClient,
    reader: FileImportReader,
    subjects: FileImportSubjects,
    objects: ObjectStore,
    last_deliveries: kv::Store,
    fetcher: F,
    policy: RedeliveryPolicy,
    clock: C,
}

/// One delivery of an event, as the worker handles it.
#[derive(Debug, Clone, Copy)]
pub struct Delivery {
    /// The worker consumer that made the delivery.
    pub consumer: ConsumerIncarnation,
    /// How many times JetStream delivered the message, this one included.
    pub delivered: u64,
    /// The consumer sequence JetStream gave this delivery.
    pub consumer_seq: u64,
    /// When fetching and storing must be done by.
    pub work_deadline: Instant,
}

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("worker consumer stream failed: {0}")]
    Messages(#[from] async_nats::jetstream::consumer::StreamError),
}

#[derive(Debug, thiserror::Error)]
enum ImportFieldError {
    #[error("import state is missing {0}")]
    Missing(&'static str),
    #[error("import state field is invalid: {0}")]
    Invalid(String),
}

enum Step<T> {
    Continue(T),
    Done(Disposition),
}

impl<F: Fetcher, C: EpochClock> ImportWorker<F, C> {
    pub fn new(
        client: FilesClient,
        reader: FileImportReader,
        objects: ObjectStore,
        last_deliveries: kv::Store,
        fetcher: F,
        policy: RedeliveryPolicy,
        clock: C,
    ) -> Self {
        let subjects = reader.subjects().clone();
        Self {
            client,
            reader,
            subjects,
            objects,
            last_deliveries,
            fetcher,
            policy,
            clock,
        }
    }

    /// Pulls from the worker consumer, at most [`FETCH_CAP`] messages at once,
    /// until `shutdown` resolves.
    pub async fn run(
        self: Arc<Self>,
        consumer: PullConsumer,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), WorkerError> {
        // A worker that outlives a recreate of its consumer keeps stamping
        // the old incarnation, so the backstop drops its records and the
        // max-deliveries advisory alone closes those attempts.
        let incarnation = ConsumerIncarnation::of(consumer.cached_info());
        let messages = consumer.stream().max_messages_per_batch(FETCH_CAP).messages().await?;
        messages
            .take_until(shutdown)
            .for_each_concurrent(FETCH_CAP, |message| {
                let worker = Arc::clone(&self);
                async move {
                    match message {
                        Ok(message) => worker.process(message, incarnation).await,
                        Err(error) => tracing::warn!(%error, "worker consumer delivered an error"),
                    }
                }
            })
            .await;
        Ok(())
    }

    async fn process(&self, message: async_nats::jetstream::Message, consumer: ConsumerIncarnation) {
        let received = Instant::now();
        let (delivered, consumer_seq) = match message.info() {
            Ok(info) => (
                u64::try_from(info.delivered).unwrap_or(u64::MAX),
                info.consumer_sequence,
            ),
            Err(error) => {
                tracing::warn!(%error, "worker message carries no delivery info");
                return;
            }
        };
        let ack_wait = self.policy.ack_wait();
        let delivery = Delivery {
            consumer,
            delivered,
            consumer_seq,
            work_deadline: received + ack_wait.saturating_sub(DELIVERY_RECORD_RESERVE),
        };
        let handled = tokio::time::timeout_at(
            received + ack_wait,
            self.handle(
                message.subject.as_str(),
                message.headers.as_ref(),
                &message.payload,
                delivery,
            ),
        )
        .await;
        let Ok(disposition) = handled else {
            tracing::warn!(subject = %message.subject, delivered, "delivery outlived its ack wait; JetStream redelivers it");
            return;
        };
        let ack = match &disposition {
            Disposition::Ack(Handled::Unreadable(cause)) => {
                tracing::warn!(subject = %message.subject, %cause, "acking an import event no delivery can handle");
                AckKind::Ack
            }
            Disposition::Ack(handled) => {
                tracing::debug!(subject = %message.subject, ?handled, "acking import event");
                AckKind::Ack
            }
            Disposition::Nak { delay, cause } => {
                tracing::warn!(subject = %message.subject, delivered, ?delay, %cause, "naking import event");
                AckKind::Nak(Some(*delay))
            }
        };
        // A settlement still queued in the client past the ack wait is no
        // ack JetStream saw, so the delivery is left to its redelivery.
        match tokio::time::timeout_at(received + ack_wait, message.ack_with(ack)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "failed to settle import event"),
            Err(_) => {
                tracing::warn!(subject = %message.subject, delivered, "settlement outlived the ack wait; JetStream redelivers it");
            }
        }
    }

    /// Decides what one delivery of a `FileImport` event leads to.
    pub async fn handle(
        &self,
        subject: &str,
        headers: Option<&HeaderMap>,
        payload: &[u8],
        delivery: Delivery,
    ) -> Disposition {
        let delivered = delivery.delivered;
        let attempt = match AttemptEvent::read(headers, payload) {
            Ok(AttemptEvent::Opened(attempt)) => attempt,
            Ok(_) => return Disposition::Ack(Handled::Ignored),
            Err(error) => return Disposition::Ack(Handled::Unreadable(error.to_string())),
        };
        let file_import_id = match self.subjects.file_import_id(subject) {
            Ok(id) => id,
            Err(error) => return Disposition::Ack(Handled::Unreadable(error.to_string())),
        };
        // Best effort: a delivery whose record is missing still starts its
        // attempt, which hands it to the deadline pass, and JetStream still
        // raises its max-deliveries advisory. Naking here would only leave
        // the attempt unstarted, with no record either.
        if self.policy.is_last_delivery(delivered) {
            let record = LastDelivery {
                consumer: delivery.consumer,
                delivered,
                consumer_seq: delivery.consumer_seq,
            };
            if let Err(error) = record.record(&self.last_deliveries, &file_import_id, attempt).await {
                tracing::warn!(%error, "the backstop cannot see this last delivery");
            }
        }
        match self.prepare(&file_import_id, attempt, delivered).await {
            Step::Continue(request) => self.import(request, attempt, delivery).await,
            Step::Done(disposition @ Disposition::Ack(Handled::AttemptClosed)) => {
                // The sweeper may have folded the closing event before the
                // record above was written, and records never expire.
                if self.policy.is_last_delivery(delivered)
                    && let Err(error) =
                        last_delivery::clear(&self.last_deliveries, file_import_id.as_str(), attempt.get()).await
                {
                    tracing::warn!(%error, "a closed attempt keeps its last-delivery record");
                }
                disposition
            }
            Step::Done(disposition) => disposition,
        }
    }

    async fn prepare(
        &self,
        file_import_id: &FileImportId,
        attempt: AttemptNumber,
        delivered: u64,
    ) -> Step<FetchRequest> {
        let loaded = match self.reader.load(file_import_id).await {
            Ok(loaded) => loaded,
            Err(error) if error.is_permanent() => {
                return Step::Done(Disposition::Ack(Handled::Unreadable(error.to_string())));
            }
            Err(error) => return Step::Done(self.nak(delivered, &error)),
        };
        let Some(recorded) = loaded.state.attempts.iter().find(|known| known.number == attempt.get()) else {
            return Step::Done(self.nak(delivered, &format!("attempt {attempt:?} is not on the stream yet")));
        };
        if recorded.outcome.is_set() {
            return Step::Done(Disposition::Ack(Handled::AttemptClosed));
        }
        // A field this version cannot read may come from a newer event
        // format, so a newer worker may still take the delivery.
        let request = match fetch_request(file_import_id, &loaded.state) {
            Ok(request) => request,
            Err(error) => return Step::Done(self.nak(delivered, &error)),
        };
        let now = self.now();
        if recorded.started_at.is_set() {
            let deadline = recorded
                .attempt_deadline
                .as_option()
                .and_then(|deadline| datetime_from_timestamp(deadline).ok());
            return match deadline {
                Some(deadline) if now < deadline => Step::Continue(request),
                Some(_) => Step::Done(Disposition::Ack(Handled::PastDeadline)),
                None => Step::Done(Disposition::Ack(Handled::Unreadable(
                    "started attempt has no readable deadline".to_owned(),
                ))),
            };
        }
        let start = match wire::start_attempt(file_import_id, attempt, now, self.policy.budget()) {
            Ok(start) => start,
            Err(error) => return Step::Done(self.nak(delivered, &error)),
        };
        match self.send(&start, delivered).await {
            Ok(()) => Step::Continue(request),
            Err(disposition) => Step::Done(disposition),
        }
    }

    async fn import(&self, request: FetchRequest, attempt: AttemptNumber, delivery: Delivery) -> Disposition {
        let delivered = delivery.delivered;
        if let Some(declared) = request
            .declared
            .declared_size()
            .filter(|size| *size > request.max_bytes)
        {
            let detail = format!("declared size {declared} exceeds the {} byte cap", request.max_bytes);
            return self
                .record_failure(
                    &request.file_import_id,
                    attempt,
                    FetchFailureReason::TooLarge,
                    detail,
                    delivered,
                )
                .await;
        }
        let Ok(fetched) = tokio::time::timeout_at(delivery.work_deadline, self.fetcher.fetch(&request)).await else {
            let cause = "the fetch outlived the delivery's ack wait";
            if !self.policy.is_last_delivery(delivered) {
                return self.nak(delivered, &cause);
            }
            return self
                .record_failure(
                    &request.file_import_id,
                    attempt,
                    FetchFailureReason::ProviderUnavailable,
                    cause.to_owned(),
                    delivered,
                )
                .await;
        };
        let file = match fetched {
            Ok(file) => file,
            Err(error @ FetchError::Transient { .. }) if !self.policy.is_last_delivery(delivered) => {
                return self.nak(delivered, &error);
            }
            Err(error) => {
                return self
                    .record_failure(
                        &request.file_import_id,
                        attempt,
                        error.reason().reason(),
                        error.detail().to_owned(),
                        delivered,
                    )
                    .await;
            }
        };
        let size = file.bytes.len() as u64;
        if size > request.max_bytes {
            let detail = format!("fetched {size} bytes, over the {} byte cap", request.max_bytes);
            return self
                .record_failure(
                    &request.file_import_id,
                    attempt,
                    FetchFailureReason::TooLarge,
                    detail,
                    delivered,
                )
                .await;
        }
        let digest = Sha256Digest::new(Sha256::digest(&file.bytes).into());
        if let Some(mismatch) = integrity_mismatch(&file, size, &digest) {
            if !self.policy.is_last_delivery(delivered) {
                return self.nak(delivered, &mismatch);
            }
            return self
                .record_failure(
                    &request.file_import_id,
                    attempt,
                    FetchFailureReason::IntegrityMismatch,
                    mismatch,
                    delivered,
                )
                .await;
        }
        let locator = StorageLocator::for_delivery(&request.file_import_id, attempt, DeliveryNonce::generate());
        let put = tokio::time::timeout_at(
            delivery.work_deadline,
            self.objects.put(locator.as_str(), &mut file.bytes.as_ref()),
        )
        .await;
        let stored = match put {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("the object put outlived the delivery's ack wait".to_owned()),
        };
        if let Err(cause) = stored {
            if !self.policy.is_last_delivery(delivered) {
                return self.nak(delivered, &cause);
            }
            return self
                .record_failure(
                    &request.file_import_id,
                    attempt,
                    FetchFailureReason::StorageUnavailable,
                    cause,
                    delivered,
                )
                .await;
        }
        let claim_check = ClaimCheck::new(locator, digest);
        let media_type = file
            .media_type
            .or_else(|| request.declared.media_type().map(str::to_owned));
        let stored = wire::record_stored(
            &request.file_import_id,
            attempt,
            &claim_check,
            size,
            media_type,
            self.now(),
        );
        match self.send(&stored, delivered).await {
            Ok(()) => Disposition::Ack(Handled::Stored(claim_check)),
            Err(disposition) => disposition,
        }
    }

    async fn record_failure(
        &self,
        file_import_id: &FileImportId,
        attempt: AttemptNumber,
        reason: FetchFailureReason,
        detail: String,
        delivered: u64,
    ) -> Disposition {
        let recordable = match RecordableFailureReason::new(reason) {
            Ok(recordable) => recordable,
            Err(error) => return Disposition::Ack(Handled::Unreadable(error.to_string())),
        };
        let command = wire::record_failure(file_import_id, attempt, recordable, Some(detail));
        match self.send(&command, delivered).await {
            Ok(()) => Disposition::Ack(Handled::Failed(reason)),
            Err(disposition) => disposition,
        }
    }

    /// Sends a command, turning anything but acceptance into the disposition
    /// the delivery ends with.
    async fn send<M: buffa::Message + buffa::MessageName>(
        &self,
        command: &WireCommand<M>,
        delivered: u64,
    ) -> Result<(), Disposition> {
        match self.client.send(command).await {
            Ok(CommandOutcome::Accepted { .. }) => Ok(()),
            Ok(CommandOutcome::Refused { code, message }) => {
                tracing::info!(%code, %message, "files module refused a worker command");
                Err(Disposition::Ack(Handled::Refused(code)))
            }
            Ok(CommandOutcome::Fault(status)) => Err(self.nak(delivered, &status.message)),
            Err(error @ ClientError::Request { .. } | error @ ClientError::Undecodable { .. }) => {
                Err(self.nak(delivered, &error))
            }
        }
    }

    fn nak(&self, delivered: u64, cause: &dyn std::fmt::Display) -> Disposition {
        Disposition::Nak {
            delay: self.policy.nak_delay(delivered, None),
            cause: cause.to_string(),
        }
    }

    fn now(&self) -> DateTime<Utc> {
        DateTime::<Utc>::from(self.clock.system_time())
    }
}

fn integrity_mismatch(file: &FetchedFile, size: u64, digest: &Sha256Digest) -> Option<String> {
    if let Some(announced) = file.announced_size.filter(|announced| *announced != size) {
        return Some(format!("provider announced {announced} bytes, sent {size}"));
    }
    file.announced_digest
        .filter(|announced| announced != digest)
        .map(|_| "content digest differs from the one the provider announced".to_owned())
}

fn fetch_request(file_import_id: &FileImportId, import: &state::State) -> Result<FetchRequest, ImportFieldError> {
    let invalid = |error: &dyn std::fmt::Display| ImportFieldError::Invalid(error.to_string());
    Ok(FetchRequest {
        file_import_id: file_import_id.clone(),
        provider_ref: ProviderFileRef::try_from(
            import
                .provider_ref
                .as_option()
                .ok_or(ImportFieldError::Missing("provider_ref"))?,
        )
        .map_err(|error| invalid(&error))?,
        location_hint: import
            .location_hint
            .as_option()
            .map(ProviderLocation::try_from)
            .transpose()
            .map_err(|error| invalid(&error))?,
        connection: ConnectionResourceName::try_from(
            import
                .connection
                .as_option()
                .ok_or(ImportFieldError::Missing("connection"))?,
        )
        .map_err(|error| invalid(&error))?,
        declared: DeclaredFile::try_from(
            import
                .declared
                .as_option()
                .ok_or(ImportFieldError::Missing("declared"))?,
        )
        .map_err(|error| invalid(&error))?,
        max_bytes: import.max_bytes.ok_or(ImportFieldError::Missing("max_bytes"))?,
    })
}
