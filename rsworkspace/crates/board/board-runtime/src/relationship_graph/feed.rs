use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use async_nats::jetstream::{
    self, ErrorCode,
    context::PublishErrorKind,
    kv,
    message::PublishMessage,
    stream::{RawMessageError, RawMessageErrorKind},
};
use board_domain::issue_relationships::{IssueGraph, RelationshipEvent};
use trogon_decider::{EventData, EventDecode, EventEncode};
use trogon_decider_nats::{StreamStoreError, TROGON_EVENT_HEADER_PREFIX, TROGON_EVENT_TYPE, record_stream_message};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, CommandExecution, DiscardAndReplaySnapshotFailure,
    FrequencySnapshot, ReadFrom, ReadSnapshotRequest, ReadSnapshotResponse, ReadStreamRequest, ReadStreamResponse,
    ReplayChunkSize, Snapshot, SnapshotPayloadEncode, SnapshotRead, SnapshotType, SnapshotWrite, Snapshots,
    StreamAppend, StreamPosition, StreamRead, StreamWritePrecondition, TokioSnapshotTaskScheduler,
    WriteSnapshotRequest, WriteSnapshotResponse,
    snapshot::{EncodedSnapshot, decode_snapshot},
};
use trogon_std::UuidV7Generator;
use trogonai_proto::board::relationships::state_v1::IssueGraphSnapshot;

use super::constants::{EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT, FILTER, MAX_SNAPSHOT_BYTES, SNAPSHOT};
use crate::Store;
use crate::relationship_scope::{IssueRef, map_references};
use crate::snapshot::PAGE;

type FeedSnapshots<'a> =
    Snapshots<'a, Feed, FrequencySnapshot, TokioSnapshotTaskScheduler, DiscardAndReplaySnapshotFailure>;

/// The tenant-wide relationship feed: every board's relationship subject read as one ordered stream.
///
/// The relationship graph is a tenant-wide invariant, so its optimistic-concurrency guard is the
/// last sequence of the whole feed rather than of one board's subject. Writes to any other subject
/// of the events stream never conflict with it.
#[derive(Clone)]
pub(crate) struct Feed {
    js: jetstream::Context,
    stream: jetstream::stream::Stream,
    bucket: kv::Store,
    board: String,
    observed: Arc<AtomicU64>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FeedError {
    #[error("the relationship feed changed since it was read")]
    Conflict,
    #[error(transparent)]
    Fetch(#[from] RawMessageError),
    #[error(transparent)]
    Record(#[from] StreamStoreError),
    #[error("relationship event could not be decoded: {0}")]
    Decode(String),
    #[error("relationship event could not be encoded: {0}")]
    Encode(String),
    #[error("relationship subject is missing its board")]
    MissingBoard,
    #[error("relationship append carries {0} events, exactly one is required")]
    EventCount(usize),
    #[error("relationship event header is invalid: {0}")]
    Header(String),
    #[error("relationship event identity was already recorded")]
    Duplicate,
    #[error(transparent)]
    Publish(#[from] jetstream::context::PublishError),
    #[error(transparent)]
    Position(#[from] trogon_decider_runtime::InvalidStreamPositionError),
}

impl Store {
    pub(crate) fn relationship_feed(&self, board: &str) -> Feed {
        Feed {
            js: self.js.clone(),
            stream: self.stream.clone(),
            bucket: self.snapshots.clone(),
            board: board.to_owned(),
            observed: Arc::default(),
        }
    }
}

impl Feed {
    pub(crate) fn command<'a, C>(
        &'a self,
        command: &'a C,
    ) -> CommandExecution<'a, Feed, C, FeedSnapshots<'a>, UuidV7Generator>
    where
        C: trogon_decider::Decider<StreamId = str>,
    {
        CommandExecution::new(self, command)
            .with_snapshot(Snapshots::new(self, FrequencySnapshot::new(PAGE)))
            .with_task_runtime(TokioSnapshotTaskScheduler)
            .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
            .with_replay_chunk_size(ReplayChunkSize::new(PAGE))
    }

    fn subject(&self) -> String {
        format!(
            "trogonai.board.v1.events.{}.issue_relationships.relationships",
            self.board
        )
    }

    async fn last(&self) -> Result<Option<u64>, FeedError> {
        match self.stream.get_last_raw_message_by_subject(FILTER).await {
            Ok(message) => Ok(Some(message.sequence)),
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

fn requalify(event: &mut trogon_decider_runtime::Event, board: &str) -> Result<(), FeedError> {
    let Some(mut change) = RelationshipEvent::decode(EventData::new(&event.r#type, &event.content))
        .map_err(|error| FeedError::Decode(error.to_string()))?
        .into_decoded()
    else {
        return Ok(());
    };
    map_references(&mut change, |id| Ok(IssueRef::parse(board, id)?.qualified()))
        .map_err(|error| FeedError::Decode(error.to_string()))?;
    event.content = change.encode().map_err(|error| FeedError::Encode(error.to_string()))?;
    Ok(())
}

impl StreamRead<str> for Feed {
    type Error = FeedError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, FeedError> {
        self.read_stream_bounded(request, u64::MAX).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, str>,
        max_events: u64,
    ) -> Result<ReadStreamResponse, FeedError> {
        let last = self.last().await?;
        let mut response = ReadStreamResponse {
            current_position: last.map(StreamPosition::try_new).transpose()?,
            events: Vec::new(),
        };
        let Some(last) = last else {
            return Ok(response);
        };
        let mut next = match request.from {
            ReadFrom::Beginning => 1,
            ReadFrom::Position(position) => position.as_u64(),
        };
        while next <= last && (response.events.len() as u64) < max_events {
            let message = match self.stream.get_first_raw_message_by_subject(FILTER, next).await {
                Ok(message) if message.sequence <= last => message,
                Ok(_) => break,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(error) => return Err(error.into()),
            };
            let board = message
                .subject
                .split('.')
                .nth(4)
                .ok_or(FeedError::MissingBoard)?
                .to_owned();
            next = message.sequence + 1;
            let mut recorded = record_stream_message(message, request.stream_id)?;
            requalify(&mut recorded.event, &board)?;
            response.events.push(recorded);
        }
        Ok(response)
    }
}

impl StreamAppend<str> for Feed {
    type Error = FeedError;

    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, FeedError> {
        let [event] = request.events.as_slice() else {
            return Err(FeedError::EventCount(request.events.len()));
        };
        let mut event = event.clone();
        let board = self.board.clone();
        let mut change = RelationshipEvent::decode(EventData::new(&event.r#type, &event.content))
            .map_err(|error| FeedError::Decode(error.to_string()))?
            .into_decoded()
            .ok_or_else(|| FeedError::Decode(format!("unknown relationship event type {}", event.r#type)))?;
        map_references(&mut change, |id| Ok(IssueRef::parse(&board, id)?.relative(&board)))
            .map_err(|error| FeedError::Decode(error.to_string()))?;
        event.content = change.encode().map_err(|error| FeedError::Encode(error.to_string()))?;

        let guard = match request.stream_write_precondition {
            StreamWritePrecondition::At(position) => Some((FILTER, position.as_u64())),
            StreamWritePrecondition::NoStream => Some((FILTER, 0)),
            _ => None,
        };
        let published = publish_guarded(&self.js, self.subject(), &event, guard).await?;
        Ok(AppendStreamResponse {
            stream_position: StreamPosition::try_new(published)?,
        })
    }

    fn classify_append_failure(&self, error: &FeedError) -> AppendFailure {
        match error {
            FeedError::Conflict => AppendFailure::WriteConflict,
            _ => AppendFailure::Fatal,
        }
    }
}

/// Publishes one event, guarded by the last sequence of every subject matching `guard.0`.
pub(crate) async fn publish_guarded(
    js: &jetstream::Context,
    subject: String,
    event: &trogon_decider_runtime::Event,
    guard: Option<(&str, u64)>,
) -> Result<u64, FeedError> {
    let mut message = PublishMessage::build()
        .payload(event.content.clone().into())
        .message_id(event.id.to_string())
        .header(TROGON_EVENT_TYPE, event.r#type.as_str());
    for (name, value) in event.headers.iter() {
        message = message.header(
            format!("{TROGON_EVENT_HEADER_PREFIX}{}", name.as_str()),
            value
                .as_str()
                .parse::<async_nats::HeaderValue>()
                .map_err(|error| FeedError::Header(error.to_string()))?,
        );
    }
    if let Some((filter, expected)) = guard {
        message = message
            .expected_last_subject_sequence(expected)
            .header(EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT, filter);
    }
    match js.send_publish(subject, message).await?.await {
        Ok(ack) if ack.duplicate => Err(FeedError::Duplicate),
        Ok(ack) => Ok(ack.sequence),
        Err(error)
            if error.kind() == PublishErrorKind::WrongLastSequence
                || std::error::Error::source(&error)
                    .and_then(|e| e.downcast_ref::<async_nats::jetstream::Error>())
                    .is_some_and(|e| e.error_code() == ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT) =>
        {
            Err(FeedError::Conflict)
        }
        Err(error) => Err(error.into()),
    }
}

impl SnapshotRead<IssueGraphSnapshot, str> for Feed {
    type Error = io::Error;

    async fn read_snapshot(
        &self,
        _request: ReadSnapshotRequest<'_, str>,
    ) -> io::Result<ReadSnapshotResponse<IssueGraphSnapshot>> {
        let entry = self.bucket.entry(SNAPSHOT).await.map_err(io::Error::other)?;
        self.observed
            .store(entry.as_ref().map_or(0, |e| e.revision), Ordering::Relaxed);
        let Some(entry) = entry.filter(|e| e.operation == kv::Operation::Put) else {
            return Ok(ReadSnapshotResponse { snapshot: None });
        };
        let Ok(encoded) = EncodedSnapshot::from_bytes(&entry.value) else {
            return Ok(ReadSnapshotResponse { snapshot: None });
        };
        let Ok(snapshot) = decode_snapshot::<IssueGraphSnapshot>(encoded) else {
            return Ok(ReadSnapshotResponse { snapshot: None });
        };
        if !IssueGraph::from(snapshot.payload.clone()).has_consistent_hierarchy() {
            return Ok(ReadSnapshotResponse { snapshot: None });
        }
        Ok(ReadSnapshotResponse {
            snapshot: Some(Snapshot::new(snapshot.position, snapshot.payload)),
        })
    }
}

impl SnapshotWrite<IssueGraphSnapshot, str> for Feed {
    type Error = io::Error;

    async fn write_snapshot(
        &self,
        request: WriteSnapshotRequest<'_, IssueGraphSnapshot, str>,
    ) -> io::Result<WriteSnapshotResponse> {
        let snapshot_type = IssueGraphSnapshot::snapshot_type().map_err(io::Error::other)?;
        let payload = SnapshotPayloadEncode::encode(&request.snapshot.payload).map_err(io::Error::other)?;
        let value = EncodedSnapshot::new(snapshot_type.as_str(), request.snapshot.position, payload)
            .into_bytes()
            .map_err(io::Error::other)?;
        if value.len() <= MAX_SNAPSHOT_BYTES {
            self.bucket
                .update(SNAPSHOT, value.into(), self.observed.load(Ordering::Relaxed))
                .await
                .map_err(io::Error::other)?;
        }
        Ok(WriteSnapshotResponse)
    }
}
