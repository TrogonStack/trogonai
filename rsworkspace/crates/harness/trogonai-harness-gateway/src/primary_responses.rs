//! The managed route accepts one text message and never exposes provider diagnostics or replay.

use std::mem;

use bytes::{Buf, Bytes};
use futures_util::{Stream, StreamExt, stream};
use serde_json::Value;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, StreamEvent};
use trogonai_harness_host::http::ResponseBody;
use trogonai_harness_types::{FinishReason, ProviderCompletion, ProviderUsage, json::is_strict_document};

use crate::constants::{MAX_EVENT_BYTES, PRIMARY_MAX_OUTPUT_TOKENS, PRIMARY_MAX_TEXT_BYTES};
use crate::responses_reducer::{StreamLimits, checked_accumulated_size};

/// Decode a managed Responses body, yielding only text and one confirmed completion.
///
/// Dropping the stream releases the body, including while a read is pending.
/// Once a response has started, any undecidable outcome must prevent a retry.
pub fn primary_text_stream(body: ResponseBody, expected_model: &str) -> EventStream {
    decode(body, expected_model, Source::Direct)
}

/// Decode a signed relay response. Only the relay's clean EOF confirms
/// settlement of the upstream invocation after `response.completed`.
pub fn primary_relay_text_stream(body: ResponseBody, expected_model: &str) -> EventStream {
    decode(body, expected_model, Source::Relay)
}

/// Strict SSE framing for managed relay protocols. Consumers must also
/// validate the provider lifecycle and require EOF after its terminal event.
pub fn primary_relay_sse(body: ResponseBody) -> impl Stream<Item = Result<Value, ProviderError>> + Send {
    stream::try_unfold(Frames::new(body, Source::Relay), |mut frames| async move {
        let event = frames.read_event().await.map_err(|Invalid| unknown())?;
        Ok(event.map(|event| (event, frames)))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Direct,
    Relay,
}

fn unknown() -> ProviderError {
    ProviderError::OutcomeUnknown("the managed provider response did not complete".to_owned())
}

fn decode(body: ResponseBody, expected_model: &str, source: Source) -> EventStream {
    let decoder = Decoder {
        frames: Frames::new(body, source),
        source,
        message: Message {
            expected_model: expected_model.to_owned(),
            ..Message::default()
        },
    };
    Box::pin(stream::unfold(Some(decoder), |state| async move {
        let mut decoder = state?;
        match decoder.next().await {
            Ok(event @ StreamEvent::Content(_)) => Some((Ok(event), Some(decoder))),
            Ok(event) => Some((Ok(event), None)),
            Err(Invalid) => Some((Err(unknown()), None)),
        }
    }))
}

struct Invalid;

struct Decoder {
    frames: Frames,
    source: Source,
    message: Message,
}

impl Decoder {
    async fn next(&mut self) -> Result<StreamEvent, Invalid> {
        loop {
            let event = self.frames.read_event().await?.ok_or(Invalid)?;
            if self.source == Source::Relay {
                self.message.check_relay(&event)?;
            }
            if let Some(output) = self.message.apply(&event)? {
                if self.source == Source::Relay
                    && matches!(output, StreamEvent::Finished(_))
                    && self.frames.read_event().await?.is_some()
                {
                    return Err(Invalid);
                }
                return Ok(output);
            }
        }
    }
}

struct Frames {
    body: ResponseBody,
    chunk: Bytes,
    skip_lf: bool,
    first_line: bool,
    limits: StreamLimits,
    event_bytes: usize,
}

impl Frames {
    fn new(body: ResponseBody, source: Source) -> Self {
        let mut limits = StreamLimits::default();
        let mut event_bytes = MAX_EVENT_BYTES;
        if source == Source::Relay {
            limits.aggregate_bytes = 2 * 1024 * 1024;
            limits.events = 16_384;
            event_bytes = 512 * 1024;
        }
        Self {
            body,
            chunk: Bytes::new(),
            skip_lf: false,
            first_line: true,
            limits,
            event_bytes,
        }
    }

    // Keep partially received lines across reads. Each wire byte is consumed once,
    // even when the transport splits a UTF-8 character or a CRLF across buffers.
    async fn read_event(&mut self) -> Result<Option<Value>, Invalid> {
        let mut data = String::new();
        let mut name = None;
        let mut line = Vec::new();
        let mut remaining = self.event_bytes;
        let mut empty_reads = 0;
        loop {
            while self.chunk.is_empty() {
                let Some(chunk) = self.body.next().await else {
                    return if line.is_empty() && data.is_empty() && name.is_none() {
                        Ok(None)
                    } else {
                        Err(Invalid)
                    };
                };
                self.chunk = chunk.map_err(|_| Invalid)?;
                // Do not spin indefinitely on a transport that never makes progress.
                if self.chunk.is_empty() {
                    empty_reads += 1;
                    if empty_reads > 1024 {
                        return Err(Invalid);
                    }
                    continue;
                }
                empty_reads = 0;
                self.limits.aggregate_bytes = self
                    .limits
                    .aggregate_bytes
                    .checked_sub(self.chunk.len())
                    .ok_or(Invalid)?;
            }
            let byte = self.chunk.get_u8();
            if mem::take(&mut self.skip_lf) && byte == b'\n' {
                continue;
            }
            remaining = remaining.checked_sub(1).ok_or(Invalid)?;
            if !matches!(byte, b'\r' | b'\n') {
                line.push(byte);
                continue;
            }
            self.skip_lf = byte == b'\r';
            let raw = std::str::from_utf8(&line).map_err(|_| Invalid)?;
            let field = if mem::take(&mut self.first_line) {
                raw.strip_prefix('\u{feff}').unwrap_or(raw)
            } else {
                raw
            };
            if field.is_empty() {
                if data.is_empty() {
                    if name.is_some() {
                        return Err(Invalid);
                    }
                    remaining = self.event_bytes;
                    line.clear();
                    continue;
                }
                self.limits.events = self.limits.events.checked_sub(1).ok_or(Invalid)?;
                if !is_strict_document(&data) {
                    return Err(Invalid);
                }
                let event: Value = serde_json::from_str(&data).map_err(|_| Invalid)?;
                if name.is_some() && name.as_deref() != event["type"].as_str() {
                    return Err(Invalid);
                }
                return Ok(Some(event));
            }
            let (key, value) = field.split_once(':').ok_or(Invalid)?;
            let value = value.strip_prefix(' ').unwrap_or(value);
            match key {
                "" => {}
                "event" if name.is_none() => name = Some(value.to_owned()),
                "data" => {
                    data.push_str(value);
                    data.push('\n');
                }
                _ => return Err(Invalid),
            }
            line.clear();
        }
    }
}

// Lifecycle notifications may be omitted. If present they must follow wire order.
#[derive(Default, PartialEq, PartialOrd)]
enum Phase {
    #[default]
    Start,
    Created,
    InProgress,
    ItemAdded,
    PartAdded,
    Text,
    TextDone,
    PartDone,
    ItemDone,
}

#[derive(Default)]
struct Message {
    expected_model: String,
    phase: Phase,
    item_id: Option<String>,
    response_id: Option<String>,
    sequence: Option<u64>,
    text: String,
}

impl Message {
    fn check_relay(&self, event: &Value) -> Result<(), Invalid> {
        let kind = event["type"].as_str().ok_or(Invalid)?;
        let response = &event["response"];
        let opening = matches!(kind, "response.created" | "response.in_progress");
        if self.phase == Phase::Start && !opening {
            return Err(Invalid);
        }
        if (opening || kind == "response.completed") && response["model"] != self.expected_model {
            return Err(Invalid);
        }
        if kind == "response.completed"
            && (self.text.trim().is_empty()
                || !response["output"].is_array()
                || !response["usage"]["input_tokens"].is_u64()
                || !response["usage"]["output_tokens"].is_u64())
        {
            return Err(Invalid);
        }
        Ok(())
    }

    fn apply(&mut self, event: &Value) -> Result<Option<StreamEvent>, Invalid> {
        if !event["error"].is_null()
            || event.get("output_index").is_some_and(|index| index.as_u64() != Some(0))
            || event
                .get("content_index")
                .is_some_and(|index| index.as_u64() != Some(0))
        {
            return Err(Invalid);
        }
        if let Some(sequence) = event.get("sequence_number") {
            let next = sequence.as_u64().ok_or(Invalid)?;
            if self.sequence.replace(next).is_some_and(|last| next <= last) {
                return Err(Invalid);
            }
        }
        check_id(&mut self.item_id, event.get("item_id"))?;
        let response = &event["response"];
        let kind = event["type"].as_str().ok_or(Invalid)?;
        self.phase = match kind {
            "response.created" | "response.in_progress" if self.phase < Phase::InProgress => {
                self.check_response(response, "in_progress")?;
                if response
                    .get("output")
                    .is_some_and(|items| !items.as_array().is_some_and(Vec::is_empty))
                {
                    return Err(Invalid);
                }
                match kind {
                    "response.created" if self.phase == Phase::Start => Phase::Created,
                    "response.in_progress" => Phase::InProgress,
                    _ => return Err(Invalid),
                }
            }
            "response.output_item.added" if self.phase < Phase::ItemAdded => {
                self.check_item(&event["item"], false)?;
                Phase::ItemAdded
            }
            "response.content_part.added" if self.phase < Phase::PartAdded => {
                check_part(&event["part"], "")?;
                Phase::PartAdded
            }
            "response.output_text.delta" if self.phase <= Phase::Text => {
                let delta = event["delta"].as_str().ok_or(Invalid)?;
                checked_accumulated_size(self.text.len(), delta.len(), PRIMARY_MAX_TEXT_BYTES).map_err(|_| Invalid)?;
                self.text.push_str(delta);
                self.phase = Phase::Text;
                return Ok((!delta.is_empty()).then(|| StreamEvent::Content(delta.to_owned())));
            }
            "response.output_text.done" if self.phase == Phase::Text && event["text"] == self.text => Phase::TextDone,
            "response.content_part.done" if self.phase >= Phase::Text && self.phase < Phase::PartDone => {
                check_part(&event["part"], &self.text)?;
                Phase::PartDone
            }
            "response.output_item.done" if self.phase >= Phase::Text && self.phase < Phase::ItemDone => {
                self.check_item(&event["item"], true)?;
                Phase::ItemDone
            }
            "response.completed" if !self.text.is_empty() => {
                self.check_response(response, "completed")?;
                if let Some(output) = response.get("output") {
                    let [item] = output.as_array().ok_or(Invalid)?.as_slice() else {
                        return Err(Invalid);
                    };
                    self.check_item(item, true)?;
                }
                let usage = &response["usage"];
                if !usage.is_null() && !usage.is_object() {
                    return Err(Invalid);
                }
                let count = |key: &str| usage.get(key).map(|n| n.as_u64().ok_or(Invalid)).transpose();
                let output_tokens = count("output_tokens")?;
                if output_tokens.is_some_and(|tokens| tokens > PRIMARY_MAX_OUTPUT_TOKENS) {
                    return Err(Invalid);
                }
                return Ok(Some(StreamEvent::Finished(Box::new(ProviderCompletion {
                    content: Some(mem::take(&mut self.text)),
                    finish_reason: Some(FinishReason::Stop),
                    usage: ProviderUsage {
                        input_tokens: count("input_tokens")?,
                        output_tokens,
                        ..ProviderUsage::default()
                    },
                    ..ProviderCompletion::default()
                }))));
            }
            _ => return Err(Invalid),
        };
        Ok(None)
    }

    fn check_response(&mut self, response: &Value, status: &str) -> Result<(), Invalid> {
        if response
            .get("model")
            .is_some_and(|model| model.as_str() != Some(&self.expected_model))
            || response["status"] != status
            || !response["error"].is_null()
            || !response["incomplete_details"].is_null()
        {
            return Err(Invalid);
        }
        check_id(&mut self.response_id, response.get("id"))
    }

    fn check_item(&mut self, item: &Value, done: bool) -> Result<(), Invalid> {
        let status = if done { "completed" } else { "in_progress" };
        if item["type"] != "message" || item["role"] != "assistant" || item["status"] != status {
            return Err(Invalid);
        }
        check_id(&mut self.item_id, item.get("id"))?;
        match item["content"].as_array().ok_or(Invalid)?.as_slice() {
            [] if !done => Ok(()),
            [part] if done => check_part(part, &self.text),
            _ => Err(Invalid),
        }
    }
}

fn check_part(part: &Value, expected: &str) -> Result<(), Invalid> {
    if part["type"] == "output_text" && part["text"] == expected {
        Ok(())
    } else {
        Err(Invalid)
    }
}

fn check_id(seen: &mut Option<String>, value: Option<&Value>) -> Result<(), Invalid> {
    if let Some(value) = value {
        let id = value.as_str().filter(|id| !id.is_empty()).ok_or(Invalid)?;
        if seen.get_or_insert_with(|| id.to_owned()).as_str() != id {
            return Err(Invalid);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
