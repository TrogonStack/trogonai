//! Shared helpers for direct Responses SSE transport.

use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::HttpStatus;
use trogonai_harness_types::ProviderCompletion;

use crate::responses_reducer::{Reducer, ReducerError, ResponsesStreamSink, StreamLimits};
use crate::sse::{SseError, SseReader, SseSource};

/// How a non-success HTTP status is classified for a direct Responses turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFailureKind {
    /// The provider rejected the request shape.
    InvalidRequest,
    /// Credentials were missing or rejected.
    Unauthorized,
    /// The caller is not allowed to use this route.
    Forbidden,
    /// The request body exceeded a provider limit.
    RequestTooLarge,
    /// The provider asked for a slower rate.
    RateLimited,
    /// The provider failed on its side.
    ServerError,
    /// An upstream the provider depends on failed.
    BadGateway,
    /// The provider is temporarily unavailable.
    Unavailable,
    /// The provider stopped waiting for an upstream answer.
    GatewayTimeout,
    /// Any other provider-specific refusal.
    ProviderError,
}

/// The failure a provider names with a code string instead of a status, when it
/// is one of the few names whose meaning is unambiguous.
///
/// Every `Some` is a failure that may pass if the request is sent again:
///
/// - `rate_limit_exceeded`, `rate_limited`, `rate_limit_error` →
///   [`StreamFailureKind::RateLimited`]
/// - `server_error` → [`StreamFailureKind::ServerError`]
/// - `capacity_exceeded`, `overloaded`, `overloaded_error`,
///   `service_unavailable` → [`StreamFailureKind::Unavailable`]
///
/// `None` means the code is not one of these. Callers treat it as a problem with
/// the request itself (for example `invalid_prompt`), so it is not retried.
#[must_use]
pub(crate) fn named_failure_kind(code: &str) -> Option<StreamFailureKind> {
    match code {
        "rate_limit_exceeded" | "rate_limited" | "rate_limit_error" => Some(StreamFailureKind::RateLimited),
        "server_error" => Some(StreamFailureKind::ServerError),
        "capacity_exceeded" | "overloaded" | "overloaded_error" | "service_unavailable" => {
            Some(StreamFailureKind::Unavailable)
        }
        _ => None,
    }
}

/// Maps one HTTP status to the failure kind a stream reports.
#[must_use]
pub const fn failure_kind(status: HttpStatus) -> StreamFailureKind {
    match status.code() {
        400 => StreamFailureKind::InvalidRequest,
        401 => StreamFailureKind::Unauthorized,
        403 => StreamFailureKind::Forbidden,
        413 => StreamFailureKind::RequestTooLarge,
        429 => StreamFailureKind::RateLimited,
        500 => StreamFailureKind::ServerError,
        502 => StreamFailureKind::BadGateway,
        503 => StreamFailureKind::Unavailable,
        504 => StreamFailureKind::GatewayTimeout,
        _ => StreamFailureKind::ProviderError,
    }
}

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

#[cfg(test)]
mod tests;
