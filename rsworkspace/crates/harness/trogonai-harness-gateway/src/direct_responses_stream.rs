//! HTTP streaming for direct OpenAI Responses providers.

use std::collections::VecDeque;
use std::future::Future;
use std::mem;

use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, StreamEvent};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::http::{HttpError, ResponseBody};
use trogonai_harness_types::{HttpStatus, ToolCallId, ToolName};

use crate::responses_reducer::{Reducer, ReducerError, ResponsesStreamSink, StreamLimits};
use crate::responses_stream::{StreamFailureKind, failure_kind};
use crate::sse::{SseError, SseReadError, SseReader, SseSource};
use crate::stall::{StallWindow, StreamStallWatch};

struct BufferSource<'a> {
    buffer: &'a [u8],
    offset: usize,
}

impl SseSource for BufferSource<'_> {
    fn peek(&mut self, _minimum: usize) -> Result<&[u8], SseReadError> {
        let rest = &self.buffer[self.offset..];
        if rest.is_empty() {
            Err(SseReadError::EndOfStream)
        } else {
            Ok(rest)
        }
    }

    fn consume(&mut self, count: usize) {
        self.offset = (self.offset + count).min(self.buffer.len());
    }
}

/// Turns Responses sink callbacks into the stream events the agent consumes.
pub(crate) struct EventCollector {
    queue: VecDeque<StreamEvent>,
    current_tool_id: Option<String>,
}

impl EventCollector {
    pub(crate) fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            current_tool_id: None,
        }
    }

    pub(crate) fn drain(&mut self) -> Vec<StreamEvent> {
        self.queue.drain(..).collect()
    }
}

impl ResponsesStreamSink for EventCollector {
    fn content_delta(&mut self, chunk: &str) {
        self.queue.push_back(StreamEvent::Content(chunk.to_owned()));
    }

    fn reasoning_delta(&mut self, chunk: &str) {
        self.queue.push_back(StreamEvent::Reasoning(chunk.to_owned()));
    }

    fn tool_input_delta(&mut self, chunk: &str) {
        let Some(id) = self.current_tool_id.as_deref() else {
            return;
        };
        if let Ok(tool_id) = ToolCallId::new(id) {
            self.queue.push_back(StreamEvent::ToolArguments {
                id: tool_id,
                chunk: chunk.to_owned(),
            });
        }
    }

    fn tool_started(&mut self, id: &str, name: &str, _label: Option<&str>, _arguments_json: Option<&str>) {
        self.current_tool_id = Some(id.to_owned());
        if let (Ok(tool_id), Ok(tool_name)) = (ToolCallId::new(id), ToolName::new(name)) {
            self.queue.push_back(StreamEvent::ToolCallStarted {
                id: tool_id,
                name: tool_name,
            });
        }
    }
}

struct StreamState {
    body: Option<ResponseBody>,
    buffer: Vec<u8>,
    reader: SseReader,
    reducer: Reducer,
    collector: EventCollector,
    limits: StreamLimits,
    cancel: CancelToken,
    content_capture: Option<usize>,
    watch: Option<StreamStallWatch>,
    finished: bool,
    pending: VecDeque<Result<StreamEvent, ProviderError>>,
}

impl StreamState {
    fn process_buffer(&mut self) -> Result<bool, ProviderError> {
        loop {
            let mut source = BufferSource {
                buffer: &self.buffer,
                offset: 0,
            };
            let event = match self.reader.next(&mut source, &self.cancel) {
                Ok(Some(json_text)) => json_text.to_owned(),
                Ok(None) => break,
                Err(error) => return Err(map_sse_error(error)),
            };
            let consumed = source.offset;
            self.buffer.drain(..consumed);
            if let Some(watch) = &mut self.watch {
                watch.mark_progress();
            }
            if event == "[DONE]" {
                return Ok(true);
            }
            if self
                .reducer
                .apply_json(
                    &event,
                    &mut self.collector,
                    &self.cancel,
                    self.content_capture,
                    self.limits,
                )
                .map_err(map_reducer_error)?
            {
                return Ok(true);
            }
            self.pending
                .extend(self.collector.drain().into_iter().map(Ok::<_, ProviderError>));
        }
        Ok(false)
    }

    /// Settles the turn once the body has nothing more to give. `terminal`
    /// says whether the provider closed the stream itself; without it, a body
    /// that ran dry was cut, not answered wrongly.
    fn finish(&mut self, terminal: bool) -> Result<(), ProviderError> {
        self.body = None;
        self.finished = true;
        let completion =
            mem::take(&mut self.reducer)
                .finish(&self.cancel, self.limits)
                .map_err(|error| match error {
                    ReducerError::StreamIncomplete if !terminal => transport_error(HttpError::Transport {
                        message: error.to_string(),
                        possibly_delivered: true,
                    }),
                    error => map_reducer_error(error),
                })?;
        self.pending.push_back(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(())
    }

    fn stop(&mut self) {
        self.finished = true;
        self.body = None;
        self.pending.clear();
    }
}

fn map_sse_error(error: SseError) -> ProviderError {
    match error {
        SseError::Cancelled => ProviderError::Cancelled,
        SseError::EventTooLarge | SseError::StreamTooLarge => {
            ProviderError::Malformed("responses SSE event exceeded a limit".to_owned())
        }
        SseError::ReadFailed => ProviderError::Malformed("responses SSE read failed".to_owned()),
    }
}

fn map_reducer_error(error: ReducerError) -> ProviderError {
    match error {
        ReducerError::Cancelled => ProviderError::Cancelled,
        other => ProviderError::Malformed(other.to_string()),
    }
}

/// Turns one Responses SSE body into the event stream the agent consumes.
pub fn decode_responses_stream(
    body: ResponseBody,
    cancel: CancelToken,
    limits: StreamLimits,
    max_line_bytes: usize,
    max_total_bytes: Option<usize>,
    content_capture: Option<usize>,
    stall: Option<StallWindow>,
) -> EventStream {
    let watch = stall.map(|window| window.watch(cancel.clone()));
    let state = StreamState {
        body: Some(body),
        buffer: Vec::new(),
        reader: SseReader::new(max_line_bytes, max_total_bytes),
        reducer: Reducer::new(),
        collector: EventCollector::new(),
        limits,
        cancel,
        content_capture,
        watch,
        finished: false,
        pending: VecDeque::new(),
    };

    Box::pin(futures_util::stream::unfold(state, |mut state| async move {
        loop {
            if state.cancel.is_cancelled() && (!state.finished || !state.pending.is_empty()) {
                state.stop();
                return Some((Err(ProviderError::Cancelled), state));
            }
            if let Some(event) = state.pending.pop_front() {
                return Some((event, state));
            }
            if state.finished {
                return None;
            }
            let next = {
                let cancelled = state.cancel.cancelled();
                let body = state.body.as_mut().expect("unfinished stream owns its body");
                let read = async {
                    match &mut state.watch {
                        Some(watch) => watch.next_chunk(body).await,
                        None => Ok(body.next().await),
                    }
                };
                futures_util::pin_mut!(cancelled, read);
                match select(cancelled, read).await {
                    Either::Left(_) => Err(ProviderError::Cancelled),
                    Either::Right((chunk, _)) => chunk.map_err(transport_error),
                }
            };
            let body_exhausted = match next {
                Ok(Some(Ok(chunk))) => {
                    state.buffer.extend_from_slice(&chunk);
                    false
                }
                Ok(Some(Err(error))) => {
                    state.stop();
                    return Some((Err(transport_error(error)), state));
                }
                Ok(None) => true,
                Err(error) => {
                    state.stop();
                    return Some((Err(error), state));
                }
            };
            let terminal = match state.process_buffer() {
                Ok(terminal) => terminal,
                Err(error) => {
                    state.finished = true;
                    state.body = None;
                    state.pending.push_back(Err(error));
                    continue;
                }
            };
            state.pending.extend(state.collector.drain().into_iter().map(Ok));
            if (terminal || body_exhausted)
                && let Err(error) = state.finish(terminal)
            {
                state.pending.push_back(Err(error));
            }
        }
    }))
}

fn transport_error(error: HttpError) -> ProviderError {
    match error {
        HttpError::Cancelled => ProviderError::Cancelled,
        HttpError::InvalidRequest(message) => ProviderError::BadRequest(message),
        HttpError::Timeout => ProviderError::Transport {
            message: "the provider did not answer in time".to_owned(),
            failure: trogonai_harness_contracts::provider::NetworkFailure {
                cause: trogonai_harness_contracts::provider::NetworkFailureCause::TransportInterrupted,
                delivery: trogonai_harness_contracts::provider::Delivery::PossiblySent,
            },
        },
        HttpError::StreamStalled => ProviderError::Transport {
            message: "the provider stream stalled".to_owned(),
            failure: trogonai_harness_contracts::provider::NetworkFailure {
                cause: trogonai_harness_contracts::provider::NetworkFailureCause::StreamStalled,
                delivery: trogonai_harness_contracts::provider::Delivery::PossiblySent,
            },
        },
        HttpError::Transport {
            message,
            possibly_delivered,
        } => ProviderError::Transport {
            message,
            failure: trogonai_harness_contracts::provider::NetworkFailure {
                cause: trogonai_harness_contracts::provider::NetworkFailureCause::TransportInterrupted,
                delivery: if possibly_delivered {
                    trogonai_harness_contracts::provider::Delivery::PossiblySent
                } else {
                    trogonai_harness_contracts::provider::Delivery::DefinitelyUnsent
                },
            },
        },
    }
}

pub(crate) async fn until_cancelled<T>(
    cancel: &CancelToken,
    operation: impl Future<Output = T>,
) -> Result<T, ProviderError> {
    let cancelled = cancel.cancelled();
    futures_util::pin_mut!(cancelled, operation);
    match select(cancelled, operation).await {
        Either::Left(_) => Err(ProviderError::Cancelled),
        Either::Right((result, _)) => Ok(result),
    }
}

/// Reads at most `limit` bytes from one error body.
pub async fn read_error_body(mut body: ResponseBody, limit: usize) -> String {
    let mut collected = Vec::new();
    while collected.len() < limit {
        let Some(Ok(chunk)) = body.next().await else {
            break;
        };
        let room = limit - collected.len();
        collected.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    String::from_utf8_lossy(&collected).into_owned()
}

/// Maps one HTTP refusal to the provider error a caller can retry on.
#[must_use]
pub fn provider_error_for_failure(kind: StreamFailureKind, detail: String) -> ProviderError {
    match kind {
        StreamFailureKind::Unauthorized | StreamFailureKind::Forbidden => ProviderError::Unauthorized(detail),
        StreamFailureKind::RateLimited => match ProviderError::from_upstream(429, detail) {
            ProviderError::QuotaExhausted => ProviderError::QuotaExhausted,
            _ => ProviderError::RateLimited { retry_after: None },
        },
        StreamFailureKind::InvalidRequest | StreamFailureKind::RequestTooLarge => ProviderError::BadRequest(detail),
        StreamFailureKind::ServerError
        | StreamFailureKind::BadGateway
        | StreamFailureKind::Unavailable
        | StreamFailureKind::GatewayTimeout
        | StreamFailureKind::ProviderError => ProviderError::Upstream {
            status: 502,
            message: detail,
        },
    }
}

pub(crate) fn provider_error_for_response(status: HttpStatus, detail: &str) -> ProviderError {
    if status == HttpStatus::new(429)
        && matches!(
            ProviderError::from_upstream(429, detail.to_owned()),
            ProviderError::QuotaExhausted
        )
    {
        return ProviderError::QuotaExhausted;
    }
    provider_error_for_failure(failure_kind(status), crate::error_message(status, detail))
}

/// Builds one JSON POST with the headers direct Responses transport expects.
pub fn responses_post(url: impl Into<String>, payload: &str) -> trogonai_harness_host::http::HttpRequest {
    trogonai_harness_host::http::HttpRequest::post_json(url, Bytes::copy_from_slice(payload.as_bytes()))
        .header("content-type", "application/json")
        .header("user-agent", crate::provider::USER_AGENT)
}

#[cfg(test)]
mod tests;
