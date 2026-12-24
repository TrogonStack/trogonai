//! Event journal adapter for streams that hold one decider subject per append.

use async_nats::jetstream::{
    self, ErrorCode,
    context::PublishErrorKind,
    message::PublishMessage,
    stream::{RawMessageError, RawMessageErrorKind},
};
use std::sync::Arc;
use trogon_decider::{EventData, EventDecode, Evolve};
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, TROGON_EVENT_HEADER_PREFIX, TROGON_EVENT_TYPE, record_stream_message,
    subject_current_position,
};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadFrom, ReadStreamRequest, ReadStreamResponse,
    StreamAppend, StreamPosition, StreamRead, StreamWritePrecondition,
};

#[derive(Debug, thiserror::Error)]
pub(crate) enum JournalError {
    #[error("the journal subject changed since it was read")]
    Conflict,
    #[error(transparent)]
    Fetch(#[from] RawMessageError),
    #[error(transparent)]
    Record(#[from] StreamStoreError),
    #[error("journal subject is invalid: {0}")]
    Subject(String),
    #[error("journal append carries {0} events, exactly one is required")]
    EventCount(usize),
    #[error("journal event header is invalid: {0}")]
    Header(String),
    #[error("journal event identity was already recorded")]
    Duplicate,
    #[error(transparent)]
    Publish(#[from] jetstream::context::PublishError),
    #[error(transparent)]
    Position(#[from] trogon_decider_runtime::InvalidStreamPositionError),
}

/// An event stream, read and appended one subject at a time. Its NATS handles, over 1 KB, sit
/// behind an `Arc` to keep them out of the futures that hold a `Journal`.
#[derive(Clone)]
pub(crate) struct Journal {
    handles: Arc<JournalHandles>,
    stream_name: &'static str,
}

struct JournalHandles {
    js: jetstream::Context,
    stream: jetstream::stream::Stream,
}

impl Journal {
    pub(crate) fn new(js: jetstream::Context, stream: jetstream::stream::Stream, stream_name: &'static str) -> Self {
        Self {
            handles: Arc::new(JournalHandles { js, stream }),
            stream_name,
        }
    }

    pub(crate) fn stream(&self) -> &jetstream::stream::Stream {
        &self.handles.stream
    }

    /// Replays one subject from `after` (exclusive) through its head into `state`.
    pub(crate) async fn replay<E, S>(&self, subject: &StreamSubject, after: u64, state: S) -> anyhow::Result<(u64, S)>
    where
        E: EventDecode,
        S: Evolve<E>,
        S::Error: Send + Sync + 'static,
    {
        let from = match StreamPosition::try_new(after.saturating_add(1)) {
            Ok(position) if after > 0 => ReadFrom::Position(position),
            _ => ReadFrom::Beginning,
        };
        let response = self
            .read_stream(ReadStreamRequest {
                stream_id: subject.as_str(),
                from,
            })
            .await?;
        let mut state = state;
        let mut revision = after;
        for recorded in response.events {
            let event = E::decode(EventData::new(&recorded.event.r#type, &recorded.event.content))?
                .into_decoded()
                .ok_or_else(|| anyhow::anyhow!("unknown journal event type {}", recorded.event.r#type))?;
            state = state.evolve(&event)?;
            revision = recorded.stream_position.as_u64();
        }
        Ok((
            response
                .current_position
                .map_or(revision, |position| position.as_u64().max(revision)),
            state,
        ))
    }
}

fn subject(stream_id: &str) -> Result<StreamSubject, JournalError> {
    StreamSubject::new(stream_id).map_err(|error| JournalError::Subject(error.to_string()))
}

impl StreamRead<str> for Journal {
    type Error = JournalError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, JournalError> {
        self.read_stream_bounded(request, u64::MAX).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, str>,
        max_events: u64,
    ) -> Result<ReadStreamResponse, JournalError> {
        let subject = subject(request.stream_id)?;
        let current_position = subject_current_position(self.stream(), &subject).await?;
        let mut response = ReadStreamResponse {
            current_position,
            events: Vec::new(),
        };
        let Some(head) = current_position.map(StreamPosition::as_u64) else {
            return Ok(response);
        };
        let mut next = match request.from {
            ReadFrom::Beginning => 1,
            ReadFrom::Position(position) => position.as_u64(),
        };
        while next <= head && (response.events.len() as u64) < max_events {
            let message = match self
                .stream()
                .get_first_raw_message_by_subject(subject.as_str(), next)
                .await
            {
                Ok(message) if message.sequence <= head && message.subject.as_str() == subject.as_str() => message,
                Ok(_) => break,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(error) => return Err(error.into()),
            };
            next = message.sequence.saturating_add(1);
            response.events.push(record_stream_message(message, request.stream_id)?);
        }
        Ok(response)
    }
}

impl StreamAppend<str> for Journal {
    type Error = JournalError;

    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, JournalError> {
        let [event] = request.events.as_slice() else {
            return Err(JournalError::EventCount(request.events.len()));
        };
        let mut message = PublishMessage::build()
            .payload(event.content.clone().into())
            .message_id(event.id.to_string())
            .header(TROGON_EVENT_TYPE, event.r#type.as_str())
            .expected_stream(self.stream_name);
        for (name, value) in event.headers.iter() {
            message = message.header(
                format!("{TROGON_EVENT_HEADER_PREFIX}{}", name.as_str()),
                value
                    .as_str()
                    .parse::<async_nats::HeaderValue>()
                    .map_err(|error| JournalError::Header(error.to_string()))?,
            );
        }
        message = match request.stream_write_precondition {
            StreamWritePrecondition::At(position) => message.expected_last_subject_sequence(position.as_u64()),
            StreamWritePrecondition::NoStream => message.expected_last_subject_sequence(0),
            _ => message,
        };
        let published = match self
            .handles
            .js
            .send_publish(request.stream_id.to_owned(), message)
            .await?
            .await
        {
            Ok(ack) if ack.duplicate => return Err(JournalError::Duplicate),
            Ok(ack) => ack.sequence,
            Err(error)
                if error.kind() == PublishErrorKind::WrongLastSequence
                    || std::error::Error::source(&error)
                        .and_then(|e| e.downcast_ref::<async_nats::jetstream::Error>())
                        .is_some_and(|e| e.error_code() == ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT) =>
            {
                return Err(JournalError::Conflict);
            }
            Err(error) => return Err(error.into()),
        };
        Ok(AppendStreamResponse {
            stream_position: StreamPosition::try_new(published)?,
        })
    }

    fn classify_append_failure(&self, error: &JournalError) -> AppendFailure {
        match error {
            JournalError::Conflict => AppendFailure::WriteConflict,
            _ => AppendFailure::Fatal,
        }
    }
}
