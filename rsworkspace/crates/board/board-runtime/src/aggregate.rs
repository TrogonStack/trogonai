use async_nats::jetstream::stream::RawMessageError;
use trogon_decider_nats::{
    JetStreamStore, JetStreamStoreError, StreamStoreError, StreamSubjectResolver, record_stream_message,
};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadFrom, ReadStreamRequest, ReadStreamResponse,
    StreamAppend, StreamRead,
};

use crate::{ResolveError, Resolver};

pub(crate) struct Aggregate(pub(crate) JetStreamStore<Resolver>);

#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadError {
    #[error(transparent)]
    Resolve(#[from] ResolveError),
    #[error(transparent)]
    Fetch(#[from] RawMessageError),
    #[error(transparent)]
    Decode(#[from] StreamStoreError),
    #[error("aggregate read returned an event outside the requested subject or sequence range")]
    OutsideRange,
}

impl StreamRead<str> for Aggregate {
    type Error = ReadError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, ReadError> {
        self.read_stream_bounded(request, u64::MAX).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, str>,
        max_events: u64,
    ) -> Result<ReadStreamResponse, ReadError> {
        let stream = self.0.events_stream();
        let resolver = self.0.subject_resolver();
        let state = resolver.resolve_subject_state(stream, request.stream_id).await?;
        if !resolver.scope.contains(&state.subject) {
            return Err(ReadError::OutsideRange);
        }
        let mut response = ReadStreamResponse {
            current_position: state.current_position,
            events: Vec::new(),
        };
        let Some(last) = state.current_position else {
            return Ok(response);
        };
        let mut next = match request.from {
            ReadFrom::Beginning => 1,
            ReadFrom::Position(position) => position.as_u64(),
        };
        // A finite read needs no broker consumer. Pin the end before fetching so concurrent appends
        // cannot change this page's high-water mark.
        while next <= last.as_u64() && (response.events.len() as u64) < max_events {
            let message = stream
                .raw_message_builder()
                .next_by_subject(state.subject.as_str())
                .sequence(next)
                .send()
                .await?;
            let sequence = message.sequence;
            if message.subject.as_str() != state.subject.as_str() || !(next..=last.as_u64()).contains(&sequence) {
                return Err(ReadError::OutsideRange);
            }
            response.events.push(record_stream_message(message, request.stream_id)?);
            if sequence == last.as_u64() {
                break;
            }
            next = sequence + 1;
        }
        Ok(response)
    }
}

impl StreamAppend<str> for Aggregate {
    type Error = JetStreamStoreError<ResolveError>;

    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, Self::Error> {
        self.0.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        StreamAppend::<str>::classify_append_failure(&self.0, error)
    }
}
