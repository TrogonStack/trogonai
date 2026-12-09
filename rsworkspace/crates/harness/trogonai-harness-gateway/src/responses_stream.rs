//! Shared helpers for direct Responses SSE transport.

use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::ProviderCompletion;

use crate::responses_reducer::{Reducer, ReducerError, ResponsesStreamSink, StreamLimits};
use crate::sse::{SseError, SseReader, SseSource};

/// Reads one Responses SSE body into a completion.
///
/// # Errors
///
/// Returns [`ReducerError`] or [`SseError`] when framing or reduction fails.
pub fn consume_responses_sse<S: SseSource>(
    source: &mut S,
    cancel: &CancelToken,
    sink: &mut dyn ResponsesStreamSink,
    content_capture_limit: Option<usize>,
    limits: StreamLimits,
    max_event_bytes: usize,
    max_total_bytes: Option<usize>,
) -> Result<ProviderCompletion, ConsumeResponsesSseError> {
    let mut reducer = Reducer::new();
    let mut reader = SseReader::new(max_event_bytes, max_total_bytes);
    while let Some(json_text) = reader.next(source, cancel).map_err(map_sse_error)? {
        if json_text == "[DONE]" {
            break;
        }
        if reducer.apply_json(json_text, sink, cancel, content_capture_limit, limits)? {
            break;
        }
    }
    reducer.finish(cancel, limits).map_err(Into::into)
}

/// Why one Responses SSE body could not be consumed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConsumeResponsesSseError {
    /// SSE framing failed.
    #[error(transparent)]
    Sse(#[from] SseError),
    /// Event reduction failed.
    #[error(transparent)]
    Reducer(#[from] ReducerError),
}

fn map_sse_error(error: SseError) -> ConsumeResponsesSseError {
    match error {
        SseError::EventTooLarge => ReducerError::EventTooLarge.into(),
        SseError::StreamTooLarge => ReducerError::StreamTooLarge.into(),
        other => ConsumeResponsesSseError::Sse(other),
    }
}
