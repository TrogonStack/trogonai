//! Decodes one configured provider response body into stream events.

use std::collections::VecDeque;
use std::future::Future;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::{Either, select};
use trogonai_harness_contracts::provider::{RequestData, StreamEvent};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::http::{HttpError, ResponseBody};
use trogonai_harness_types::{FinishReason, ProviderCompletion, ProviderFailureCause, ProviderUsage};

use crate::anthropic_messages_protocol::AnthropicMessagesProtocolError;
use crate::anthropic_messages_reducer::{AnthropicReducer, AnthropicReducerError};
use crate::chat_completions_protocol::ChatCompletionsProtocolError;
use crate::chat_completions_reducer::{Limits, Reducer, ReducerError};
use crate::chat_stream_types::{ChatEventStream, ChatStreamError, ConfiguredStreamTiming};
use crate::openai_responses_error::OpenaiResponsesProtocolError;
use crate::responses_stream::StreamFailureKind;
use crate::retry::AGENT_STREAM_STALL_TIMEOUT;
use crate::sse::{SseError, SseReader};
use crate::stream_ended_early::StreamEndedEarly;

/// Masks `credential` in a provider's in-stream error detail.
///
/// The reducer bounds the detail before the stream can mask it, so a key that
/// straddled the bound arrives only as its opening bytes, which a whole-key
/// match would miss. A detail long enough to have been cut has any trailing
/// fragment of the key masked as well.
fn mask_in_stream_detail(detail: &str, credential: &str) -> String {
    let mut masked = crate::chat_completions_protocol::redact_error_detail(detail, credential);
    // A cut lands on a char boundary, so it can fall up to three bytes short.
    if masked.len() + 3 < crate::chat_completions_reducer::MAX_ERROR_DETAIL_BYTES {
        return masked;
    }
    let fragment = (1..credential.len())
        .rev()
        .filter(|&end| credential.is_char_boundary(end))
        .map(|end| &credential[..end])
        .find(|prefix| masked.ends_with(prefix))
        .map_or(0, str::len);
    let start = masked.len() - fragment;
    masked.replace_range(start.., &"*".repeat(fragment));
    masked
}

fn check_budget(
    timing: &ConfiguredStreamTiming,
    cancel: &CancelToken,
    deadline: Option<Duration>,
) -> Result<(), ChatStreamError> {
    if cancel.is_cancelled() {
        Err(ChatStreamError::Cancelled)
    } else if deadline.is_some_and(|deadline| timing.clock.elapsed() >= deadline) {
        Err(ChatStreamError::TimedOut)
    } else {
        Ok(())
    }
}

async fn wait_budget(
    timing: &ConfiguredStreamTiming,
    cancel: &CancelToken,
    deadline: Option<Duration>,
) -> ChatStreamError {
    loop {
        if let Err(error) = check_budget(timing, cancel, deadline) {
            return error;
        }
        let Some(deadline) = deadline else {
            cancel.cancelled().await;
            return ChatStreamError::Cancelled;
        };
        let sleep = timing.timer.sleep(deadline.saturating_sub(timing.clock.elapsed()));
        let cancelled = cancel.cancelled();
        futures_util::pin_mut!(sleep, cancelled);
        if let Either::Right(_) = select(sleep, cancelled).await {
            return ChatStreamError::Cancelled;
        }
    }
}

pub(crate) async fn bounded<T>(
    timing: &ConfiguredStreamTiming,
    cancel: &CancelToken,
    deadline: Option<Duration>,
    operation: impl Future<Output = T>,
) -> Result<T, ChatStreamError> {
    check_budget(timing, cancel, deadline)?;
    let budget = wait_budget(timing, cancel, deadline);
    futures_util::pin_mut!(budget, operation);
    match select(budget, operation).await {
        Either::Left((error, _)) => Err(error),
        Either::Right((value, _)) => {
            check_budget(timing, cancel, deadline)?;
            Ok(value)
        }
    }
}

struct ChatFraming {
    reader: SseReader,
    buffer: Vec<u8>,
    line_empty: bool,
    skip_lf: bool,
    event_wire_bytes: usize,
    total_wire_bytes: usize,
    limits: Limits,
}

impl ChatFraming {
    fn new(limits: Limits) -> Self {
        Self {
            reader: SseReader::new(limits.event_bytes, None),
            buffer: Vec::new(),
            line_empty: true,
            skip_lf: false,
            event_wire_bytes: 0,
            total_wire_bytes: 0,
            limits,
        }
    }

    fn accept(&mut self, byte: u8, cancel: &CancelToken) -> Result<Option<String>, ReducerError> {
        if self.total_wire_bytes == self.limits.total_wire_bytes {
            return Err(ReducerError::StreamTooLarge);
        }
        if self.event_wire_bytes == self.limits.event_bytes {
            return Err(ReducerError::EventTooLarge);
        }
        self.total_wire_bytes += 1;
        self.event_wire_bytes += 1;
        self.buffer.push(byte);
        if self.skip_lf {
            self.skip_lf = false;
            if byte == b'\n' {
                return Ok(None);
            }
        }
        if !matches!(byte, b'\r' | b'\n') {
            self.line_empty = false;
            return Ok(None);
        }
        self.skip_lf = byte == b'\r';
        let boundary = self.line_empty;
        self.line_empty = true;
        if !boundary {
            return Ok(None);
        }
        std::str::from_utf8(&self.buffer).map_err(|_| ReducerError::ReadFailed)?;
        let mut source = self.buffer.as_slice();
        let data = self
            .reader
            .next(&mut source, cancel)
            .map_err(|error| match error {
                SseError::ReadFailed => ReducerError::ReadFailed,
                SseError::Cancelled => ReducerError::Cancelled,
                SseError::EventTooLarge => ReducerError::EventTooLarge,
                SseError::StreamTooLarge => ReducerError::StreamTooLarge,
            })?
            .map(str::to_owned);
        self.buffer.clear();
        if data.is_some() {
            self.event_wire_bytes = 0;
        }
        Ok(data)
    }
}

/// The per-protocol half of the stream: framed payloads in, stream events and
/// one settled completion out. Framing, budgets and stall detection around it
/// are the same for every configured protocol.
pub(crate) enum ProtocolReducer {
    Chat(Reducer),
    Anthropic(AnthropicReducer),
    Responses(crate::responses_turn::ResponsesTurn),
}

impl ProtocolReducer {
    fn accept(&mut self, data: &str, cancelled: bool) -> Result<Vec<StreamEvent>, ChatStreamError> {
        match self {
            Self::Chat(reducer) => {
                let deltas = reducer.accept(data, cancelled)?;
                let mut events: Vec<StreamEvent> = deltas
                    .reasoning
                    .into_iter()
                    .flatten()
                    .map(StreamEvent::Reasoning)
                    .collect();
                events.extend(deltas.content.map(StreamEvent::Content));
                events.extend(reducer.stream_tool_events()?);
                Ok(events)
            }
            Self::Anthropic(reducer) => Ok(reducer.accept(data, cancelled)?),
            Self::Responses(reducer) => reducer.accept(data, cancelled),
        }
    }

    /// Why this protocol's stream cannot settle when the body ends before its
    /// terminal event. Each protocol names itself, so a person reading the
    /// failure knows which wire was cut.
    fn incomplete(&self) -> ChatStreamError {
        ChatStreamError::EndedEarly(match self {
            Self::Chat(_) => StreamEndedEarly::ChatCompletions,
            Self::Anthropic(_) => StreamEndedEarly::AnthropicMessages,
            Self::Responses(_) => StreamEndedEarly::OpenaiResponses,
        })
    }

    /// The usage the provider has reported so far, which a failure after it
    /// must not lose: those tokens were billed whether or not the turn settles.
    fn reported_usage(&self) -> ProviderUsage {
        match self {
            Self::Chat(reducer) => reducer.reported_usage(),
            Self::Anthropic(reducer) => reducer.reported_usage(),
            Self::Responses(reducer) => reducer.reported_usage(),
        }
    }

    fn is_done(&self) -> bool {
        match self {
            Self::Chat(reducer) => reducer.is_done(),
            Self::Anthropic(reducer) => reducer.is_done(),
            Self::Responses(reducer) => reducer.is_done(),
        }
    }

    fn finish(&mut self, cancelled: bool) -> Result<trogonai_harness_types::ProviderCompletion, ChatStreamError> {
        match self {
            Self::Chat(reducer) => Ok(reducer.finish(cancelled)?),
            Self::Anthropic(reducer) => Ok(reducer.finish(cancelled)?),
            Self::Responses(reducer) => reducer.finish(cancelled),
        }
    }
}

struct ChatStreamState {
    body: Option<ResponseBody>,
    framing: ChatFraming,
    reducer: ProtocolReducer,
    cancel: CancelToken,
    timing: ConfiguredStreamTiming,
    deadline: Option<Duration>,
    stall: Option<StallClock>,
    finished: bool,
    pending: VecDeque<Result<StreamEvent, ChatStreamError>>,
    /// The credential the request was sent with, masked out of any failure
    /// the provider reports inside the stream: a provider echoing the key in
    /// its own error message must not put it in front of a person or a log.
    credential: Option<String>,
}

/// Silence allowed between complete SSE events when the caller set no deadline.
struct StallClock {
    timeout: Duration,
    last_progress: Duration,
}

impl ChatStreamState {
    fn read_deadline(&self) -> Option<Duration> {
        match &self.stall {
            Some(stall) => Some(stall.last_progress.saturating_add(stall.timeout)),
            None => self.deadline,
        }
    }

    fn mark_progress(&mut self) {
        let now = self.timing.clock.elapsed();
        if let Some(stall) = &mut self.stall {
            stall.last_progress = now;
        }
    }

    fn stop(&mut self, error: ChatStreamError) {
        self.finished = true;
        self.body = None;
        let error = match (error, self.credential.as_deref()) {
            (ChatStreamError::Failed(mut failure), Some(credential)) => {
                failure.detail = mask_in_stream_detail(&failure.detail, credential);
                ChatStreamError::Failed(failure)
            }
            // An error the reducer could not classify carries the provider's
            // words too, and reaches a person just the same.
            (
                ChatStreamError::Protocol(ChatCompletionsProtocolError::Reducer(ReducerError::ProviderError {
                    detail,
                })),
                Some(credential),
            ) => ChatStreamError::Protocol(ChatCompletionsProtocolError::Reducer(ReducerError::ProviderError {
                detail: mask_in_stream_detail(&detail, credential),
            })),
            (error, _) => error,
        };
        let usage = self.reducer.reported_usage();
        if let Some(failed) = failed_turn(&error, usage) {
            self.pending.push_back(Ok(StreamEvent::Finished(Box::new(failed))));
            return;
        }
        self.pending.push_back(Err(error));
    }

    fn push(&mut self, chunk: &[u8]) -> Result<(), ChatStreamError> {
        check_budget(&self.timing, &self.cancel, self.deadline)?;
        for &byte in chunk {
            if self.cancel.is_cancelled() {
                return Err(ChatStreamError::Cancelled);
            }
            let Some(data) = self.framing.accept(byte, &self.cancel)? else {
                continue;
            };
            check_budget(&self.timing, &self.cancel, self.deadline)?;
            self.mark_progress();
            let events = self.reducer.accept(&data, self.cancel.is_cancelled())?;
            self.pending.extend(events.into_iter().map(Ok));
            if self.reducer.is_done() {
                let completion = self.reducer.finish(self.cancel.is_cancelled())?;
                self.pending.push_back(Ok(StreamEvent::Finished(Box::new(completion))));
                self.finished = true;
                self.body = None;
                return Ok(());
            }
        }
        Ok(())
    }
}

/// The failed turn a stream settles as when it breaks after the provider
/// reported usage, so the tokens it billed reach accounting.
///
/// Only a failure the turn loop answers the same way either way settles: a
/// server-side failure inside the stream becomes a provider failure, still
/// retryable, and a body cut off before its terminal event becomes an
/// interrupted turn. A rejection of the request, a refused credential or a
/// throttle stays an error, because the turn loop shrinks the request,
/// re-authenticates or waits on what that error says.
///
/// An answer that contradicts itself or names a call nobody can make settles
/// even when no usage was reported. Nothing about that request is in doubt: it
/// was served, it was billed, and no call in it ran, so the turn loop may ask
/// for another answer. A wire the runtime cannot read, a limit, a refusal, a
/// missing required call and a call nobody offered stay errors.
///
/// A settled failure carries no tool calls and no replay state: nothing from a
/// broken stream may run or be sent back.
fn failed_turn(error: &ChatStreamError, usage: ProviderUsage) -> Option<ProviderCompletion> {
    let (finish_reason, cause, detail) = match error {
        ChatStreamError::Protocol(ChatCompletionsProtocolError::Reducer(
            ReducerError::InconsistentFinishReason
            | ReducerError::InvalidToolCallId
            | ReducerError::InvalidToolName
            | ReducerError::InvalidToolArguments,
        ))
        | ChatStreamError::AnthropicProtocol(AnthropicMessagesProtocolError::Stream(
            AnthropicReducerError::InconsistentFinishReason
            | AnthropicReducerError::InvalidToolCallId
            | AnthropicReducerError::InvalidToolName,
        )) => (
            Some(FinishReason::ProviderError),
            Some(ProviderFailureCause::MalformedAnswer),
            error.to_string(),
        ),
        _ if !usage.is_reported() => return None,
        ChatStreamError::Failed(failure)
            if matches!(
                failure.kind,
                StreamFailureKind::ServerError
                    | StreamFailureKind::BadGateway
                    | StreamFailureKind::Unavailable
                    | StreamFailureKind::GatewayTimeout
                    | StreamFailureKind::ProviderError
            ) =>
        {
            (Some(FinishReason::ProviderError), None, failure.detail.clone())
        }
        ChatStreamError::EndedEarly(_)
        | ChatStreamError::Protocol(ChatCompletionsProtocolError::Reducer(ReducerError::IncompleteStream))
        | ChatStreamError::AnthropicProtocol(AnthropicMessagesProtocolError::Stream(
            AnthropicReducerError::IncompleteStream,
        ))
        | ChatStreamError::ResponsesProtocol(OpenaiResponsesProtocolError::Stream(
            crate::responses_reducer::ReducerError::StreamIncomplete,
        )) => (None, None, error.to_string()),
        _ => return None,
    };
    Some(ProviderCompletion {
        usage,
        provider_failure_cause: cause,
        provider_failure_detail: Some(detail),
        finish_reason,
        ..ProviderCompletion::default()
    })
}

pub(crate) fn decode_body(
    body: ResponseBody,
    request: &RequestData,
    limits: Limits,
    cancel: CancelToken,
    timing: ConfiguredStreamTiming,
    deadline: Option<Duration>,
    credential: Option<&str>,
) -> Result<ChatEventStream, ChatStreamError> {
    Ok(decode_with(
        body,
        ProtocolReducer::Chat(Reducer::new(request, limits)?),
        limits,
        cancel,
        timing,
        deadline,
        credential,
    ))
}

pub(crate) fn decode_with(
    body: ResponseBody,
    reducer: ProtocolReducer,
    limits: Limits,
    cancel: CancelToken,
    timing: ConfiguredStreamTiming,
    deadline: Option<Duration>,
    credential: Option<&str>,
) -> ChatEventStream {
    let state = ChatStreamState {
        credential: credential.map(str::to_owned),
        body: Some(body),
        framing: ChatFraming::new(limits),
        reducer,
        cancel,
        stall: deadline.is_none().then(|| StallClock {
            timeout: AGENT_STREAM_STALL_TIMEOUT,
            last_progress: timing.clock.elapsed(),
        }),
        timing,
        deadline,
        finished: false,
        pending: VecDeque::new(),
    };
    Box::pin(futures_util::stream::unfold(state, |mut state| async move {
        loop {
            if (!state.finished || !state.pending.is_empty())
                && let Err(error) = check_budget(&state.timing, &state.cancel, state.deadline)
            {
                state.pending.clear();
                state.stop(error);
            }
            if let Some(event) = state.pending.pop_front() {
                return Some((event, state));
            }
            if state.finished {
                return None;
            }
            let read_deadline = state.read_deadline();
            let next = bounded(
                &state.timing,
                &state.cancel,
                read_deadline,
                state.body.as_mut().expect("unfinished stream owns its body").next(),
            )
            .await;
            match next {
                Ok(Some(Ok(chunk))) => {
                    if let Err(error) = state.push(&chunk) {
                        state.stop(error);
                    }
                }
                Ok(Some(Err(error))) => state.stop(error.into()),
                Ok(None) => {
                    let incomplete = state.reducer.incomplete();
                    state.stop(incomplete);
                }
                Err(ChatStreamError::TimedOut) if state.stall.is_some() => {
                    state.stop(ChatStreamError::Transport(HttpError::StreamStalled));
                }
                Err(error) => state.stop(error),
            }
        }
    }))
}
