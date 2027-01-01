use super::stream_position::StreamPosition;
use crate::StreamEvent;

/// Where a stream read begins.
///
/// Inclusive semantics match KurrentDB's `StreamPosition::Position` and
/// JetStream's `OptStartSeq`: `Position(p)` returns events whose position is
/// greater than or equal to `p`. Adapters translate to their backend's native
/// "start at" primitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFrom {
    /// Reads from the first event in the stream.
    Beginning,
    /// Reads from the given position, inclusive.
    Position(StreamPosition),
}

impl ReadFrom {
    /// Reads strictly after the given position.
    ///
    /// Encapsulates the `+1` arithmetic that snapshot-resume requires when a
    /// snapshot records the position of its last applied event. The result
    /// remains inclusive `Position(p + 1)`, but callers see intent, not math.
    pub fn after(position: StreamPosition) -> Result<Self, ReadAfterOverflowError> {
        let next = position
            .as_non_zero()
            .checked_add(1)
            .ok_or(ReadAfterOverflowError { position })?;
        Ok(Self::Position(StreamPosition::new(next)))
    }
}

/// Error returned when `ReadFrom::after` would overflow `u64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("cannot read after position {position}: u64 overflow")]
pub struct ReadAfterOverflowError {
    /// Position that could not be advanced.
    pub position: StreamPosition,
}

/// Request to read events from one stream.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadStreamRequest<'a, StreamId: ?Sized> {
    /// Stream identity in the caller's domain-specific representation.
    pub stream_id: &'a StreamId,
    /// Starting point for the stream read.
    pub from: ReadFrom,
}

/// Result of reading one stream.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadStreamResponse {
    /// The latest comparable stream high-watermark observed by the store.
    ///
    /// This value is `None` when the stream has no current position. When it is
    /// present, callers may compare it with another `StreamPosition` from the
    /// same stream to answer freshness questions. Callers must not treat it as
    /// a gapless revision or event count.
    pub current_position: Option<StreamPosition>,
    /// Events returned by the read in stream order.
    pub events: Vec<StreamEvent>,
}

/// Reads event envelopes from a stream.
///
/// Implementations should return events in stream order and preserve the
/// inclusive semantics of [`ReadFrom::Position`].
pub trait StreamRead<StreamId: ?Sized>: Send + Sync {
    /// Backend-specific read error.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Reads the ordered suffix through the returned position. On a retained
    /// stream, the events and position must describe the same prefix, even
    /// when another writer appends during the read. A read beyond the end
    /// still returns the current position.
    fn read_stream(
        &self,
        request: ReadStreamRequest<'_, StreamId>,
    ) -> impl std::future::Future<Output = Result<ReadStreamResponse, Self::Error>> + Send;

    /// Reads at most `max_events` events from the requested stream.
    ///
    /// Lets a caller that only needs to know whether a stream has more than
    /// `max_events` events avoid paying for a full unbounded read. The
    /// default implementation delegates to [`StreamRead::read_stream`], so
    /// existing implementations keep compiling and behave exactly as before
    /// until they opt into a real bound by overriding this method.
    ///
    /// `max_events` is therefore a request, not a guarantee: a caller cannot
    /// assume the response holds at most `max_events` events, only that a
    /// store which overrode this method stopped fetching there. Callers that
    /// need the cap enforced must check the returned length themselves.
    fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, StreamId>,
        max_events: u64,
    ) -> impl std::future::Future<Output = Result<ReadStreamResponse, Self::Error>> + Send {
        let _ = max_events;
        self.read_stream(request)
    }
}

impl<Id: ?Sized, E: StreamRead<Id> + ?Sized> StreamRead<Id> for &E {
    type Error = E::Error;

    fn read_stream(
        &self,
        request: ReadStreamRequest<'_, Id>,
    ) -> impl std::future::Future<Output = Result<ReadStreamResponse, Self::Error>> + Send {
        (**self).read_stream(request)
    }

    fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, Id>,
        max_events: u64,
    ) -> impl std::future::Future<Output = Result<ReadStreamResponse, Self::Error>> + Send {
        (**self).read_stream_bounded(request, max_events)
    }
}
