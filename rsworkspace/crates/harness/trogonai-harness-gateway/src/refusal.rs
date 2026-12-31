//! A refused provider response, read to the end of its bounded body.

use std::time::Duration;

use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::HttpStatus;

use crate::chat_completions_protocol::redact_error_detail;
use crate::chat_stream_types::{ChatStreamError, ConfiguredStreamTiming};
use crate::provider::collect_whole_body;
use crate::stream_decode::bounded;

mod constants;
use constants::{ERROR_BODY_TIMEOUT, MAX_ERROR_BODY_BYTES};

/// A response the provider refused, read to the end of its bounded body.
pub(crate) struct Refusal {
    pub(crate) status: HttpStatus,
    pub(crate) retry_after_seconds: Option<u64>,
    /// The body as sent. It may hold the credential: use [`Self::redacted`]
    /// for anything a person or a log will see.
    pub(crate) raw: String,
}

impl Refusal {
    /// The body with the credential masked.
    pub(crate) fn redacted(&self, credential: Option<&str>) -> String {
        match credential {
            Some(value) => redact_error_detail(&self.raw, value),
            None => self.raw.clone(),
        }
    }
}

/// Reads a refused response's status, retry hint and body under the error
/// body's own time bound.
pub(crate) async fn read_refusal(
    timing: &ConfiguredStreamTiming,
    cancel: &CancelToken,
    caller_deadline: Option<Duration>,
    response: trogonai_harness_host::http::HttpResponse,
) -> Result<Refusal, ChatStreamError> {
    let retry_after_seconds = crate::retry::header_value(&response.headers, "retry-after")
        .and_then(crate::retry::retry_after_seconds)
        .or_else(|| {
            // Only a throttle's reset time is a retry hint; a router may send
            // the same header on refusals that waiting will not fix.
            (response.status == 429)
                .then(|| crate::retry::rate_limit_reset_wait(&response.headers, timing.clock.now()))
                .flatten()
                .map(|wait| wait.as_secs())
        });
    let bound = timing.clock.elapsed().saturating_add(ERROR_BODY_TIMEOUT);
    let deadline = Some(caller_deadline.map_or(bound, |deadline| deadline.min(bound)));
    // A valid JSON prefix of an incomplete refusal must not determine the retry policy.
    let raw = bounded(
        timing,
        cancel,
        deadline,
        collect_whole_body(response.body, MAX_ERROR_BODY_BYTES),
    )
    .await?
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default();
    Ok(Refusal {
        status: HttpStatus::new(response.status),
        retry_after_seconds,
        raw,
    })
}
