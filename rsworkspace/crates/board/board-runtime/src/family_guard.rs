use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadStreamRequest, ReadStreamResponse, StreamAppend,
    StreamPosition, StreamRead,
};

use crate::aggregate::{Aggregate, ReadError};
use crate::relationship_graph::{FeedError, publish_guarded};

pub(crate) const ISSUE_LEDGERS: &str = "trogonai.board.v1.events.*.issue.issues";

/// One board's issue ledger whose appends are guarded by every board's issue ledger.
///
/// Duplicate links form a tenant-wide graph, so a write that extends it must observe the last
/// sequence of the whole ledger family, not only of its own subject.
pub(crate) struct FamilyGuarded {
    pub(crate) ledger: Aggregate,
    pub(crate) js: async_nats::jetstream::Context,
    pub(crate) board: String,
    pub(crate) expected: u64,
}

impl StreamRead<str> for FamilyGuarded {
    type Error = ReadError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, ReadError> {
        self.ledger.read_stream(request).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, str>,
        max_events: u64,
    ) -> Result<ReadStreamResponse, ReadError> {
        self.ledger.read_stream_bounded(request, max_events).await
    }
}

impl StreamAppend<str> for FamilyGuarded {
    type Error = FeedError;

    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, FeedError> {
        let [event] = request.events.as_slice() else {
            return Err(FeedError::EventCount(request.events.len()));
        };
        let subject = format!("trogonai.board.v1.events.{}.issue.issues", self.board);
        let sequence = publish_guarded(&self.js, subject, event, Some((ISSUE_LEDGERS, self.expected))).await?;
        Ok(AppendStreamResponse {
            stream_position: StreamPosition::try_new(sequence)?,
        })
    }

    fn classify_append_failure(&self, error: &FeedError) -> AppendFailure {
        match error {
            FeedError::Conflict => AppendFailure::WriteConflict,
            _ => AppendFailure::Fatal,
        }
    }
}
