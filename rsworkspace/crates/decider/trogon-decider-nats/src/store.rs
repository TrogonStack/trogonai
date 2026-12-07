use std::convert::Infallible;
use std::sync::OnceLock;
use std::time::Instant;

use async_nats::jetstream::{self, kv};
use opentelemetry::metrics::Histogram;
use opentelemetry::{global, metrics::Counter};
use trogon_decider_runtime::ReadFrom;
use trogon_decider_runtime::snapshot::{
    ReadSnapshotRequest, ReadSnapshotResponse, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    WriteSnapshotRequest, WriteSnapshotResponse,
};
use trogon_decider_runtime::{
    AppendAtomicRequest, AppendAtomicResponse, AppendFailure, AppendStreamRequest, AppendStreamResponse,
    ReadStreamRequest, ReadStreamResponse, SnapshotRead, SnapshotWrite, StoreHead, StoreHeadRead,
    StoreWritePrecondition, StreamAppend, StreamAppendAtomic, StreamRead,
};
use trogon_decider_runtime::{StreamPosition, StreamWritePrecondition};
use trogon_semconv::{attribute, metric, span};

use crate::snapshot_store::{NatsSnapshotConfig, SnapshotStoreError};
use crate::stream_store::{ReadStreamError, StreamStoreError};
use crate::stream_store::{
    StreamSubjectResolver, SubjectState, append_atomic as append_atomic_subjects,
    append_stream as append_subject_stream, read_subject_stream, read_subject_stream_bounded,
};
use tracing::Instrument;

use crate::constants::METER_NAME;

struct StoreMetrics {
    append_duration: Histogram<f64>,
    append_conflicts: Counter<u64>,
}

impl StoreMetrics {
    fn new() -> Self {
        let meter = global::meter(METER_NAME);
        Self {
            append_duration: metric::build_decider_append_duration(&meter),
            append_conflicts: metric::build_decider_append_conflicts(&meter),
        }
    }
}

static METRICS: OnceLock<StoreMetrics> = OnceLock::new();

fn metrics() -> &'static StoreMetrics {
    METRICS.get_or_init(StoreMetrics::new)
}

fn write_precondition_attribute(precondition: StreamWritePrecondition) -> attribute::WritePrecondition {
    match precondition {
        StreamWritePrecondition::Any => attribute::WritePrecondition::Any,
        StreamWritePrecondition::StreamExists => attribute::WritePrecondition::StreamExists,
        StreamWritePrecondition::NoStream => attribute::WritePrecondition::NoStream,
        StreamWritePrecondition::At(_) => attribute::WritePrecondition::At,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
/// Optimistic concurrency conflict details for a failed stream append.
pub enum OptimisticConcurrencyConflictError {
    /// Stream exists but position did not match the write precondition.
    #[error("OCC conflict for stream '{stream_id}': expected {expected:?}, current position is {current_position}")]
    WithPosition {
        /// Domain stream id that was being appended.
        stream_id: String,
        /// Expected stream state supplied by the caller.
        expected: StreamWritePrecondition,
        /// Current stream position observed before publishing.
        current_position: StreamPosition,
    },
    /// Expected stream to exist but no current position was observed.
    #[error("OCC conflict for stream '{stream_id}': expected {expected:?}, stream has no current position")]
    NoPosition {
        /// Domain stream id that was being appended.
        stream_id: String,
        /// Expected stream state supplied by the caller.
        expected: StreamWritePrecondition,
    },
}

impl OptimisticConcurrencyConflictError {
    fn new(stream_id: String, expected: StreamWritePrecondition, current_position: Option<StreamPosition>) -> Self {
        match current_position {
            Some(current_position) => Self::WithPosition {
                stream_id,
                expected,
                current_position,
            },
            None => Self::NoPosition { stream_id, expected },
        }
    }
}

#[derive(Debug, thiserror::Error)]
/// Error raised by [`JetStreamStore`] read, append, and snapshot operations.
pub enum JetStreamStoreError<Error, SnapshotPayloadError = Infallible, SnapshotTypeError = Infallible> {
    /// Subject resolution failed before JetStream storage was accessed.
    #[error("failed to resolve stream subject state: {0}")]
    ResolveSubject(#[source] Error),
    /// The resolver returned a subject outside the scope it declared.
    #[error("resolved subject '{subject}' falls outside the resolver's declared scope '{scope}'")]
    SubjectOutsideScope {
        /// The subject the resolver computed.
        subject: String,
        /// The scope the resolver promised to stay inside.
        scope: String,
    },
    /// Reading stream events from JetStream failed.
    #[error("failed to read stream events: {0}")]
    ReadStream(#[source] StreamStoreError),
    /// Appending stream events to JetStream failed.
    #[error("failed to append stream events: {0}")]
    AppendStream(#[source] StreamStoreError),
    /// Reading or writing snapshots failed.
    #[error("failed to access snapshots: {0}")]
    Snapshot(#[source] SnapshotStoreError<SnapshotPayloadError, SnapshotTypeError>),
    /// Encoding or decoding a runtime payload failed.
    #[error("codec error: {0}")]
    Codec(#[source] Error),
    /// The write precondition did not match the current stream state.
    #[error("{0}")]
    OptimisticConcurrencyConflict(#[source] OptimisticConcurrencyConflictError),
    /// The atomic append precondition did not match the physical store head.
    #[error("atomic store write precondition did not match: expected {expected:?}")]
    StoreConcurrencyConflict {
        /// Expected physical store head.
        expected: StoreWritePrecondition,
    },
}

#[derive(Clone)]
/// JetStream-backed implementation of decider stream and snapshot traits.
///
/// The store is intentionally parameterized by a subject resolver so the
/// adapter does not prescribe a global subject topology. Event payload encoding
/// remains owned by `trogon-decider-runtime`; this crate persists the encoded
/// envelope and uses JetStream subject sequence guards for optimistic
/// concurrency.
pub struct JetStreamStore<Resolver> {
    js: jetstream::Context,
    events_stream: jetstream::stream::Stream,
    snapshot_bucket: kv::Store,
    snapshot_config: NatsSnapshotConfig,
    subject_resolver: Resolver,
}

impl JetStreamStore<()> {
    /// Starts building a store from existing JetStream stream and Key/Value handles.
    pub fn builder(
        js: jetstream::Context,
        events_stream: jetstream::stream::Stream,
        snapshot_bucket: kv::Store,
    ) -> JetStreamStoreBuilder {
        JetStreamStoreBuilder {
            js,
            events_stream,
            snapshot_bucket,
            snapshot_config: NatsSnapshotConfig::default(),
        }
    }
}

#[derive(Clone)]
/// Builder for [`JetStreamStore`].
pub struct JetStreamStoreBuilder {
    js: jetstream::Context,
    events_stream: jetstream::stream::Stream,
    snapshot_bucket: kv::Store,
    snapshot_config: NatsSnapshotConfig,
}

impl JetStreamStoreBuilder {
    /// Configures snapshot checkpoint behavior.
    pub fn with_snapshot_config(mut self, snapshot_config: NatsSnapshotConfig) -> Self {
        self.snapshot_config = snapshot_config;
        self
    }

    /// Completes the store with the application-owned subject resolver.
    pub fn with_subject_resolver<Resolver>(self, subject_resolver: Resolver) -> JetStreamStore<Resolver> {
        JetStreamStore {
            js: self.js,
            events_stream: self.events_stream,
            snapshot_bucket: self.snapshot_bucket,
            snapshot_config: self.snapshot_config,
            subject_resolver,
        }
    }
}

impl<Resolver> JetStreamStore<Resolver> {
    /// Returns the underlying JetStream context used for event publishes.
    pub fn as_jetstream(&self) -> &jetstream::Context {
        &self.js
    }

    /// Returns the JetStream stream used for event storage.
    pub fn events_stream(&self) -> &jetstream::stream::Stream {
        &self.events_stream
    }

    /// Returns the Key/Value bucket used for snapshot storage.
    pub fn snapshot_bucket(&self) -> &kv::Store {
        &self.snapshot_bucket
    }

    /// Returns the snapshot checkpoint configuration.
    pub fn snapshot_config(&self) -> &NatsSnapshotConfig {
        &self.snapshot_config
    }

    /// Returns the resolver used to map stream ids to JetStream subjects.
    pub fn subject_resolver(&self) -> &Resolver {
        &self.subject_resolver
    }
}

impl<StreamId, Resolver> StreamRead<StreamId> for JetStreamStore<Resolver>
where
    StreamId: std::fmt::Display + Send + Sync + ?Sized,
    Resolver: StreamSubjectResolver<StreamId>,
{
    type Error = JetStreamStoreError<Resolver::Error>;

    async fn read_stream(&self, request: ReadStreamRequest<'_, StreamId>) -> Result<ReadStreamResponse, Self::Error> {
        let stream_id = request.stream_id;
        let stream_id_text = stream_id.to_string();
        let subject_state =
            resolve_scoped_subject_state(&self.subject_resolver, self.events_stream(), stream_id).await?;
        let Some(current_position) = subject_state.current_position else {
            return Ok(ReadStreamResponse {
                current_position: None,
                events: Vec::new(),
            });
        };
        let from_sequence = stream_read_from_to_sequence(request.from);
        let to_sequence = current_position.as_u64();
        let events = read_subject_stream(
            self.events_stream(),
            stream_id_text.as_str(),
            subject_state.subject.as_str(),
            from_sequence,
            to_sequence,
        )
        .await
        .map_err(JetStreamStoreError::ReadStream)?;

        Ok(ReadStreamResponse {
            current_position: Some(current_position),
            events,
        })
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, StreamId>,
        max_events: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        let stream_id = request.stream_id;
        let stream_id_text = stream_id.to_string();
        let subject_state =
            resolve_scoped_subject_state(&self.subject_resolver, self.events_stream(), stream_id).await?;
        let Some(current_position) = subject_state.current_position else {
            return Ok(ReadStreamResponse {
                current_position: None,
                events: Vec::new(),
            });
        };
        let from_sequence = stream_read_from_to_sequence(request.from);
        let to_sequence = current_position.as_u64();
        let events = read_subject_stream_bounded(
            self.events_stream(),
            stream_id_text.as_str(),
            subject_state.subject.as_str(),
            from_sequence,
            to_sequence,
            max_events,
        )
        .await
        .map_err(JetStreamStoreError::ReadStream)?;

        Ok(ReadStreamResponse {
            current_position: Some(current_position),
            events,
        })
    }
}

/// Resolves a stream id, then holds the resolver to the scope it declared.
///
/// The scope was fixed when the resolver was constructed and the subject was
/// derived from a stream id supplied per call, so this compares two facts with
/// different origins. A resolver that declares no scope is passed through
/// unchecked, which is all the store can honestly do with a topology nobody
/// described to it.
async fn resolve_scoped_subject_state<StreamId, Resolver>(
    resolver: &Resolver,
    events_stream: &jetstream::stream::Stream,
    stream_id: &StreamId,
) -> Result<SubjectState, JetStreamStoreError<Resolver::Error>>
where
    StreamId: Send + Sync + ?Sized,
    Resolver: StreamSubjectResolver<StreamId>,
{
    let subject_state = resolver
        .resolve_subject_state(events_stream, stream_id)
        .await
        .map_err(JetStreamStoreError::ResolveSubject)?;

    if let Some(scope) = resolver.subject_scope()
        && !scope.contains(&subject_state.subject)
    {
        return Err(JetStreamStoreError::SubjectOutsideScope {
            subject: subject_state.subject.to_string(),
            scope: scope.to_string(),
        });
    }

    Ok(subject_state)
}

fn stream_read_from_to_sequence(from: ReadFrom) -> u64 {
    match from {
        ReadFrom::Beginning => 1,
        ReadFrom::Position(position) => position.as_u64(),
    }
}

impl<StreamId, Resolver> StreamAppend<StreamId> for JetStreamStore<Resolver>
where
    StreamId: std::fmt::Display + Send + Sync + ?Sized,
    Resolver: StreamSubjectResolver<StreamId>,
{
    type Error = JetStreamStoreError<Resolver::Error>;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, StreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        let stream_id = request.stream_id;
        let expected_state = request.stream_write_precondition;
        let events = request.events;
        let span = tracing::info_span!(
            span::DECIDER_APPEND_STREAM,
            otel.kind = "client",
            stream_id = %stream_id,
            write_precondition = %write_precondition_attribute(expected_state).as_str(),
        );

        async move {
            let subject_state =
                resolve_scoped_subject_state(&self.subject_resolver, self.events_stream(), stream_id).await?;
            let current_position = subject_state.current_position;
            let expected_last_subject_sequence =
                resolve_expected_last_subject_sequence(stream_id, expected_state, current_position)?;

            let append_start = Instant::now();
            let append_result = append_subject_stream(
                self.as_jetstream(),
                subject_state.subject,
                expected_last_subject_sequence,
                &events,
            )
            .await;
            metrics()
                .append_duration
                .record(append_start.elapsed().as_secs_f64(), &[]);

            let stream_position = append_result.map_err(|source| match source {
                StreamStoreError::WrongExpectedVersion => {
                    metrics().append_conflicts.add(1, &[]);
                    JetStreamStoreError::OptimisticConcurrencyConflict(OptimisticConcurrencyConflictError::new(
                        stream_id.to_string(),
                        expected_state,
                        current_position,
                    ))
                }
                other => JetStreamStoreError::AppendStream(other),
            })?;

            Ok(AppendStreamResponse { stream_position })
        }
        .instrument(span)
        .await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        match error {
            JetStreamStoreError::OptimisticConcurrencyConflict(_) => AppendFailure::WriteConflict,
            _ => AppendFailure::Fatal,
        }
    }
}

impl<Resolver: Sync> StoreHeadRead for JetStreamStore<Resolver> {
    type Error = JetStreamStoreError<Infallible>;

    async fn read_store_head(&self) -> Result<StoreHead, Self::Error> {
        let info = self.events_stream().get_info().await.map_err(|source| {
            JetStreamStoreError::ReadStream(StreamStoreError::Read(ReadStreamError::QueryStreamInfo { source }))
        })?;
        Ok(StoreHead::new(info.state.last_sequence))
    }
}

impl<StreamId, Resolver> StreamAppendAtomic<StreamId> for JetStreamStore<Resolver>
where
    StreamId: std::fmt::Display + Send + Sync + ?Sized,
    Resolver: StreamSubjectResolver<StreamId>,
{
    type Error = JetStreamStoreError<Resolver::Error>;

    async fn append_atomic(
        &self,
        request: AppendAtomicRequest<'_, StreamId>,
    ) -> Result<AppendAtomicResponse, Self::Error> {
        let mut appends = Vec::with_capacity(request.appends.len());
        for append in request.appends {
            let subject_state =
                resolve_scoped_subject_state(&self.subject_resolver, self.events_stream(), append.stream_id).await?;
            appends.push((subject_state.subject, append.events));
        }

        let append_start = Instant::now();
        let result = append_atomic_subjects(self.as_jetstream(), appends, request.store_write_precondition).await;
        metrics()
            .append_duration
            .record(append_start.elapsed().as_secs_f64(), &[]);

        result.map_err(|source| match source {
            StreamStoreError::WrongExpectedVersion => {
                metrics().append_conflicts.add(1, &[]);
                JetStreamStoreError::StoreConcurrencyConflict {
                    expected: request.store_write_precondition,
                }
            }
            other => JetStreamStoreError::AppendStream(other),
        })
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        match error {
            JetStreamStoreError::OptimisticConcurrencyConflict(_)
            | JetStreamStoreError::StoreConcurrencyConflict { .. } => AppendFailure::WriteConflict,
            _ => AppendFailure::Fatal,
        }
    }
}

impl<StreamId, Payload, Resolver> SnapshotRead<Payload, StreamId> for JetStreamStore<Resolver>
where
    StreamId: std::fmt::Display + Send + Sync + ?Sized,
    Payload: SnapshotPayloadDecode + SnapshotType + Send,
    <Payload as SnapshotPayloadDecode>::Error: std::error::Error + Send + Sync + 'static,
    <Payload as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
    Resolver: StreamSubjectResolver<StreamId>,
{
    type Error = JetStreamStoreError<
        Resolver::Error,
        <Payload as SnapshotPayloadDecode>::Error,
        <Payload as SnapshotType>::Error,
    >;

    async fn read_snapshot(
        &self,
        request: ReadSnapshotRequest<'_, StreamId>,
    ) -> Result<ReadSnapshotResponse<Payload>, Self::Error> {
        crate::snapshot_store::read_snapshot(self.snapshot_bucket(), &request.snapshot_id.to_string())
            .await
            .map(|snapshot| ReadSnapshotResponse { snapshot })
            .map_err(JetStreamStoreError::Snapshot)
    }
}

impl<StreamId, Payload, Resolver> SnapshotWrite<Payload, StreamId> for JetStreamStore<Resolver>
where
    StreamId: std::fmt::Display + Send + Sync + ?Sized,
    Payload: SnapshotPayloadEncode + SnapshotType + Send,
    <Payload as SnapshotPayloadEncode>::Error: std::error::Error + Send + Sync + 'static,
    <Payload as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
    Resolver: StreamSubjectResolver<StreamId>,
{
    type Error = JetStreamStoreError<
        Resolver::Error,
        <Payload as SnapshotPayloadEncode>::Error,
        <Payload as SnapshotType>::Error,
    >;

    async fn write_snapshot(
        &self,
        request: WriteSnapshotRequest<'_, Payload, StreamId>,
    ) -> Result<WriteSnapshotResponse, Self::Error> {
        crate::snapshot_store::write_snapshot(
            self.snapshot_bucket(),
            &request.snapshot_id.to_string(),
            request.snapshot,
        )
        .await
        .map(|()| WriteSnapshotResponse)
        .map_err(JetStreamStoreError::Snapshot)
    }
}

fn resolve_expected_last_subject_sequence<StreamId, Error>(
    stream_id: &StreamId,
    expected_state: StreamWritePrecondition,
    current_position: Option<StreamPosition>,
) -> Result<Option<u64>, JetStreamStoreError<Error>>
where
    StreamId: ToString + ?Sized,
{
    match expected_state {
        StreamWritePrecondition::Any => Ok(None),
        StreamWritePrecondition::StreamExists => current_position.map(|_| None).ok_or_else(|| {
            JetStreamStoreError::OptimisticConcurrencyConflict(OptimisticConcurrencyConflictError::new(
                stream_id.to_string(),
                StreamWritePrecondition::StreamExists,
                current_position,
            ))
        }),
        StreamWritePrecondition::NoStream => Ok(Some(0)),
        StreamWritePrecondition::At(position) => Ok(Some(position.as_u64())),
    }
}

#[cfg(test)]
mod tests;
