//! The Responses half of a configured stream.

use std::borrow::Cow;

use trogonai_harness_contracts::provider::StreamEvent;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::ProviderCompletion;

use crate::chat_completions_protocol::{Limits, redact_error_detail};
use crate::chat_stream_types::{ChatStreamError, capped_limits};
use crate::direct_responses_stream::EventCollector;
use crate::openai_responses_error::OpenaiResponsesProtocolError;
use crate::responses_reducer::{Reducer, ReducerError, StreamLimits};

mod constants;
use constants::{MAX_EVENT_BYTES, MAX_STREAM_BYTES};

/// The framing bounds of one Responses stream.
pub(crate) fn framing_limits(content_capture_limit: Option<usize>) -> Limits {
    let mut limits = capped_limits(content_capture_limit);
    limits.event_bytes = MAX_EVENT_BYTES;
    limits.total_wire_bytes = MAX_STREAM_BYTES;
    limits
}

/// The Responses half of a configured stream: framed payloads in, stream
/// events and one settled completion out.
///
/// A failure the provider reports inside the stream, as `response.failed` or
/// an `error` event, settles the turn as a completion that names it, exactly
/// as the direct Responses routes report it.
pub(crate) struct ResponsesTurn {
    reducer: Reducer,
    events: EventCollector,
    limits: StreamLimits,
    capture: Option<usize>,
    /// The credential the request was sent with. A failure event that echoes
    /// it is masked before the reducer reads it, so the key is gone before
    /// the detail is cut to length.
    credential: Option<String>,
    /// The reducer checks a token; cancellation itself arrives through the
    /// `cancelled` flag the stream passes in, so this one is never cancelled.
    cancel: CancelToken,
    done: bool,
}

impl ResponsesTurn {
    pub(crate) fn new(capture: Option<usize>, credential: Option<&str>, replay_item_ids: bool) -> Self {
        Self {
            reducer: Reducer::with_item_ids(replay_item_ids),
            events: EventCollector::new(),
            limits: StreamLimits {
                aggregate_bytes: MAX_STREAM_BYTES,
                ..StreamLimits::default()
            },
            capture,
            credential: credential.map(str::to_owned),
            cancel: CancelToken::new(),
            done: false,
        }
    }

    pub(crate) fn accept(&mut self, data: &str, cancelled: bool) -> Result<Vec<StreamEvent>, ChatStreamError> {
        if cancelled {
            return Err(ChatStreamError::Cancelled);
        }
        if self.done {
            return Ok(Vec::new());
        }
        // The API sends no such line, but a proxy in front of it may. Before a
        // terminal event it ends the stream as incomplete.
        if data == "[DONE]" {
            self.done = true;
            return Ok(Vec::new());
        }
        let masked = self
            .credential
            .as_deref()
            .filter(|_| is_failure_event(data))
            .map(|credential| redact_error_detail(data, credential));
        let data = masked.as_deref().unwrap_or(data);
        self.done = self
            .reducer
            .apply_json(data, &mut self.events, &self.cancel, self.capture, self.limits)
            .map_err(stream_error)?;
        Ok(self.events.drain())
    }

    pub(crate) const fn is_done(&self) -> bool {
        self.done
    }

    pub(crate) const fn reported_usage(&self) -> trogonai_harness_types::ProviderUsage {
        self.reducer.reported_usage()
    }

    pub(crate) fn finish(&mut self, cancelled: bool) -> Result<ProviderCompletion, ChatStreamError> {
        if cancelled {
            return Err(ChatStreamError::Cancelled);
        }
        std::mem::take(&mut self.reducer)
            .finish(&self.cancel, self.limits)
            .map_err(stream_error)
    }
}

/// Whether one payload reports a failure, and so may carry the provider's
/// words about the request, credential included.
fn is_failure_event(data: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Kind<'a> {
        #[serde(rename = "type", borrow)]
        kind: Cow<'a, str>,
    }
    // Both failure events carry an `error` key; most payloads do not, and are
    // not parsed a second time.
    data.contains("\"error\"")
        && serde_json::from_str::<Kind<'_>>(data)
            .is_ok_and(|event| matches!(event.kind.as_ref(), "error" | "response.failed"))
}

fn stream_error(error: ReducerError) -> ChatStreamError {
    match error {
        ReducerError::Cancelled => ChatStreamError::Cancelled,
        other => OpenaiResponsesProtocolError::Stream(other).into(),
    }
}
