//! Content-free Responses diagnostics. Only the transport can confirm clean EOF.
use std::{collections::BTreeMap, time::Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};

// Match the Console's answer and error budgets. A limit stops observation only.
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_BYTES: usize = 16 * 1024;
const MAX_PARTS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub result: &'static str,
    pub output: Option<&'static str>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub response_model: Option<&'static str>,
    pub first_chunk: Option<Instant>,
}

impl Outcome {
    pub(super) fn empty(result: &'static str) -> Self {
        Self {
            result,
            output: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            reasoning_tokens: None,
            response_model: None,
            first_chunk: None,
        }
    }

    fn with_metadata(mut self, response: &Value) -> Self {
        let usage = &response["usage"];
        let count = |value: &Value| value.as_i64().filter(|n| *n >= 0);
        self.input_tokens = count(&usage["input_tokens"]);
        self.output_tokens = count(&usage["output_tokens"]);
        self.cache_read_tokens = count(&usage["input_tokens_details"]["cached_tokens"])
            .filter(|n| self.input_tokens.is_none_or(|total| *n <= total));
        self.reasoning_tokens = count(&usage["output_tokens_details"]["reasoning_tokens"])
            .filter(|n| self.output_tokens.is_none_or(|total| *n <= total));
        self.response_model = response["model"].as_str().and_then(super::safe_model);
        self
    }
}

#[derive(PartialEq, Eq)]
enum Format {
    Detect,
    Json,
    Events,
}

pub struct Observer {
    status: u16,
    format: Format,
    remaining: usize,
    first: bool,
    after_cr: bool,
    buffer: Vec<u8>,
    stream: Answer,
    terminal: Option<Outcome>,
}

impl Observer {
    pub fn new(status: u16, content_type: Option<&str>) -> Self {
        let media = content_type
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let mut terminal = None;
        let format = match media.as_str() {
            _ if status != 200 => Format::Json,
            "text/event-stream" => Format::Events,
            "application/json" => Format::Json,
            value if value.starts_with("application/") && value.ends_with("+json") => Format::Json,
            "" | "text/plain" | "application/octet-stream" => Format::Detect,
            _ => {
                terminal = Some(Outcome::empty("incomplete"));
                Format::Detect
            }
        };
        Self {
            status,
            format,
            remaining: if status == 200 { MAX_BYTES } else { MAX_ERROR_BYTES },
            first: true,
            after_cr: false,
            buffer: Vec::new(),
            stream: Answer::default(),
            terminal,
        }
    }

    #[cfg(test)]
    pub fn push(&mut self, chunk: &[u8]) {
        self.push_with(chunk, |_, _| {});
    }

    pub fn push_with(&mut self, chunk: &[u8], mut output: impl FnMut(Instant, Option<Instant>)) {
        if chunk.len() > self.remaining {
            self.terminal = Some(self.fallback());
            self.buffer = Vec::new();
            return;
        }
        self.remaining -= chunk.len();
        if self.terminal.is_some() {
            return;
        }
        if !self.first && self.format == Format::Json {
            self.buffer.extend_from_slice(chunk);
            return;
        }
        for &byte in chunk {
            if self.first {
                let bom = b"\xef\xbb\xbf";
                if bom.get(self.buffer.len()) == Some(&byte) {
                    self.buffer.push(byte);
                    if self.buffer.len() == bom.len() {
                        self.buffer.clear();
                        self.first = false;
                    }
                    continue;
                }
                self.first = false;
            }
            if self.format == Format::Detect {
                if byte.is_ascii_whitespace() {
                    continue;
                }
                self.format = if byte == b'{' { Format::Json } else { Format::Events };
            }
            if self.format == Format::Json {
                self.buffer.push(byte);
                continue;
            }
            let continuation = self.after_cr && byte == b'\n';
            self.after_cr = byte == b'\r';
            if continuation {
                continue;
            }
            let byte = if self.after_cr { b'\n' } else { byte };
            if byte == b'\n' && self.buffer.last() == Some(&b'\n') {
                self.terminal = self
                    .stream
                    .event(&self.buffer, &mut output)
                    .unwrap_or_else(|()| Some(self.fallback()));
                self.buffer.clear();
                if self.terminal.is_some() {
                    break;
                }
            } else {
                self.buffer.push(byte);
            }
        }
    }

    pub fn first_chunk(&self) -> Option<Instant> {
        self.stream.first_chunk
    }

    fn fallback(&self) -> Outcome {
        Outcome::empty(match self.status {
            200 => "incomplete",
            401 => "unauthorized",
            402 => "payment_required",
            429 => "rate_limited",
            _ => "provider_error",
        })
    }

    pub fn finish(self) -> Outcome {
        Outcome {
            first_chunk: self.first_chunk(),
            ..self.outcome()
        }
    }

    fn outcome(&self) -> Outcome {
        if let Some(terminal) = self.terminal {
            return terminal;
        }
        if self.format != Format::Json || !matches!(self.status, 200 | 400 | 402..=499) {
            return self.fallback();
        }
        let Ok(document) = serde_json::from_slice::<Value>(&self.buffer) else {
            return self.fallback();
        };
        if self.status == 200
            && document["status"] == "failed"
            && document["object"] == "response"
            && identity(&document).is_ok()
        {
            return Outcome::empty(limit(&document).unwrap_or("provider_error")).with_metadata(&document);
        }
        if let Some(limit) = limit(&document) {
            return Outcome::empty(limit);
        }
        if self.status != 200 {
            return self.fallback();
        }
        if !document["error"].is_null() || document["status"] == "failed" {
            return Outcome::empty("provider_error");
        }
        if matches!(document["status"].as_str(), Some("incomplete" | "cancelled")) {
            return self.fallback().with_metadata(&document);
        }
        if document["status"] != "completed" || (document.get("object").is_none() && !document["output"].is_array()) {
            return self.fallback();
        }
        self.stream.complete(&document).unwrap_or_else(|()| self.fallback())
    }

    // A client may stop reading as soon as it sees a complete failure event.
    // A success event still needs clean EOF from the relay.
    pub(super) fn terminal_failure(&self) -> Option<Outcome> {
        self.terminal
            .filter(|outcome| self.format == Format::Events && outcome.result != "completed")
            .map(|outcome| Outcome {
                first_chunk: self.first_chunk(),
                ..outcome
            })
    }
}

fn limit(frame: &Value) -> Option<&'static str> {
    for diagnostic in [frame, &frame["error"], &frame["response"]["error"]] {
        for field in ["code", "type"] {
            match diagnostic[field].as_str() {
                Some("insufficient_quota" | "credit_balance_exhausted") => return Some("quota"),
                Some("rate_limit_exceeded") => return Some("rate_limited"),
                Some("usage_limit_reached") => return Some("usage_limit"),
                _ => {}
            }
        }
    }
    None
}

fn nonempty(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.is_empty())
}

fn part_has_output(part: &Value) -> bool {
    match part["type"].as_str() {
        Some("output_text" | "summary_text" | "reasoning_text") => nonempty(&part["text"]),
        Some("refusal") => nonempty(&part["refusal"]),
        Some("output_audio") => nonempty(&part["data"]) || nonempty(&part["transcript"]),
        _ => false,
    }
}

fn item_has_output(item: &Value) -> bool {
    let parts = |items: &Value| items.as_array().is_some_and(|items| items.iter().any(part_has_output));
    match item["type"].as_str() {
        Some("message") => item["role"] == "assistant" && parts(&item["content"]),
        Some("reasoning") => nonempty(&item["encrypted_content"]) || parts(&item["summary"]) || parts(&item["content"]),
        Some("function_call" | "mcp_call") => nonempty(&item["name"]) || nonempty(&item["arguments"]),
        Some("custom_tool_call") => nonempty(&item["name"]) || nonempty(&item["input"]),
        Some("code_interpreter_call") => nonempty(&item["code"]),
        Some("image_generation_call") => nonempty(&item["result"]),
        _ => false,
    }
}

// Timing is based on decoded output. An item id, status or signature alone is not output.
fn carries_output(event: &str, frame: &Value) -> bool {
    match event {
        "response.output_text.delta"
        | "response.refusal.delta"
        | "response.reasoning_text.delta"
        | "response.reasoning_summary_text.delta"
        | "response.function_call_arguments.delta"
        | "response.custom_tool_call_input.delta"
        | "response.mcp_call_arguments.delta"
        | "response.code_interpreter_call_code.delta"
        | "response.audio.delta"
        | "response.audio.transcript.delta" => nonempty(&frame["delta"]),
        "response.output_text.done" | "response.reasoning_text.done" | "response.reasoning_summary_text.done" => {
            nonempty(&frame["text"])
        }
        "response.refusal.done" => nonempty(&frame["refusal"]),
        "response.function_call_arguments.done" | "response.mcp_call_arguments.done" => {
            nonempty(&frame["arguments"]) || nonempty(&frame["name"])
        }
        "response.custom_tool_call_input.done" => nonempty(&frame["input"]),
        "response.code_interpreter_call_code.done" => nonempty(&frame["code"]),
        "response.image_generation_call.partial_image" => nonempty(&frame["partial_image_b64"]),
        "response.content_part.added"
        | "response.content_part.done"
        | "response.reasoning_summary_part.added"
        | "response.reasoning_summary_part.done" => part_has_output(&frame["part"]),
        "response.output_item.added" | "response.output_item.done" => item_has_output(&frame["item"]),
        "response.completed" => frame["response"]["output"]
            .as_array()
            .is_some_and(|items| items.iter().any(item_has_output)),
        _ => false,
    }
}

#[derive(Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd)]
enum Output {
    #[default]
    Empty,
    NonText,
    Text,
}

impl Output {
    fn text(value: &Value) -> Result<Self, ()> {
        Ok(if value.as_str().ok_or(())?.trim().is_empty() {
            Self::Empty
        } else {
            Self::Text
        })
    }

    fn part(value: &Value) -> Result<Self, ()> {
        match value["type"].as_str() {
            Some("output_text") => Self::text(&value["text"]),
            Some("" | "error") | None => Err(()),
            Some(_) => Ok(Self::NonText),
        }
    }

    fn item(value: &Value) -> Result<Self, ()> {
        let status = value["status"].as_str();
        if !value["error"].is_null()
            || (!value["status"].is_null() && status.is_none())
            || matches!(status, Some("failed" | "incomplete" | "cancelled" | "in_progress"))
        {
            return Err(());
        }
        match value["type"].as_str() {
            Some("message") => {
                if value["role"] != "assistant" || (!value["status"].is_null() && status != Some("completed")) {
                    return Err(());
                }
                if value["content"].is_null() {
                    return Ok(Self::Empty);
                }
                value["content"]
                    .as_array()
                    .ok_or(())?
                    .iter()
                    .try_fold(Self::Empty, |output, part| {
                        Self::part(part).map(|kind| output.max(kind))
                    })
            }
            Some("" | "error") | None => Err(()),
            Some(_) => Ok(Self::NonText),
        }
    }
}

#[derive(Default)]
struct Answer {
    created: bool,
    id: Option<[u8; 32]>,
    first_chunk: Option<Instant>,
    last_chunk: Option<Instant>,
    // Finalized items supersede their parts. Store only presence and kind.
    items: BTreeMap<u64, Output>,
    parts: BTreeMap<(u64, u64), (Output, bool)>,
}

fn identity(response: &Value) -> Result<Option<[u8; 32]>, ()> {
    if !response.is_object() {
        return Err(());
    }
    if !response["model"].is_null() {
        let model = response["model"].as_str().ok_or(())?;
        if model.is_empty() || model.len() > 256 || !model.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(());
        }
    }
    if response["id"].is_null() {
        return Ok(None);
    }
    let id = response["id"].as_str().filter(|id| !id.is_empty()).ok_or(())?;
    Ok(Some(Sha256::digest(id.as_bytes()).into()))
}

impl Answer {
    fn event(
        &mut self,
        bytes: &[u8],
        output: &mut impl FnMut(Instant, Option<Instant>),
    ) -> Result<Option<Outcome>, ()> {
        let mut name = None;
        let mut payload = String::new();
        for line in std::str::from_utf8(bytes).map_err(|_| ())?.lines() {
            if line.is_empty() {
                continue;
            }
            let (field, value) = line.split_once(':').ok_or(())?;
            match field {
                "event" => name = Some(value.trim()),
                "data" => {
                    payload.push_str(value.strip_prefix(' ').unwrap_or(value));
                    payload.push('\n');
                }
                "" | "id" | "retry" => {}
                _ => return Err(()),
            }
        }
        if payload.is_empty() {
            return Ok(None);
        }
        if payload.trim() == "[DONE]" {
            // A bare sentinel is not proof of a completed model response.
            return Err(());
        }
        let frame: Value = serde_json::from_str(&payload).map_err(|_| ())?;
        let named = name.filter(|name| !matches!(*name, "" | "message"));
        let kind = frame.get("type").map(|t| t.as_str().ok_or(())).transpose()?;
        if !frame.is_object() || named.zip(kind).is_some_and(|(a, b)| a != b) {
            return Err(());
        }
        if kind.or(named) == Some("response.failed") {
            let response = &frame["response"];
            let failure = Outcome::empty(limit(&frame).unwrap_or("provider_error"));
            return Ok(Some(
                if response["status"] == "failed" && self.id.zip(identity(response)?).is_none_or(|(a, b)| a == b) {
                    failure.with_metadata(response)
                } else {
                    failure
                },
            ));
        }
        if let Some(code) = limit(&frame) {
            return Ok(Some(Outcome::empty(code)));
        }
        if !frame["error"].is_null() || !frame["response"]["error"].is_null() {
            return Ok(Some(Outcome::empty("provider_error")));
        }
        let index = |key: &str| frame.get(key).map_or(Ok(0), |i| i.as_u64().ok_or(()));
        let event = kind.or(named).filter(|s| !s.is_empty()).ok_or(())?;
        match event {
            "error" => return Ok(Some(Outcome::empty("provider_error"))),
            "response.cancelled" | "response.incomplete" => {
                let response = &frame["response"];
                if !response.is_null() && self.id.zip(identity(response)?).is_some_and(|(a, b)| a != b) {
                    return Err(());
                }
                return Ok(Some(Outcome::empty("incomplete").with_metadata(response)));
            }
            "response.created" => {
                if self.created || !self.items.is_empty() || !self.parts.is_empty() {
                    return Err(());
                }
                self.created = true;
                self.id = identity(&frame["response"])?;
            }
            "response.output_text.delta" | "response.output_text.done" | "response.content_part.done" => {
                let key = (index("output_index")?, index("content_index")?);
                let part = self.parts.entry(key).or_default();
                if !part.1 {
                    *part = match event {
                        "response.output_text.delta" => (part.0.max(Output::text(&frame["delta"])?), false),
                        "response.output_text.done" => (Output::text(&frame["text"])?, true),
                        _ => (Output::part(&frame["part"])?, true),
                    };
                }
            }
            "response.output_item.done" => {
                let item = &frame["item"];
                let output = Output::item(item)?;
                if item["type"] != "message"
                    || item["status"] != "completed"
                    || item["content"].as_array().is_some_and(|v| !v.is_empty())
                {
                    self.items.insert(index("output_index")?, output);
                }
            }
            _ => {}
        }
        if self.parts.len() + self.items.len() > MAX_PARTS {
            return Err(());
        }
        let completed = (event == "response.completed")
            .then(|| self.complete(&frame["response"]))
            .transpose()?;
        // Snapshots can supply the first output of a stream without deltas.
        // Later snapshots repeat prior output and are not new chunks.
        let snapshot = event.ends_with(".done") || event == "response.completed";
        if (!snapshot || self.first_chunk.is_none()) && carries_output(event, &frame) {
            let now = Instant::now();
            self.first_chunk.get_or_insert(now);
            output(now, self.last_chunk.replace(now));
        }
        Ok(completed)
    }

    fn complete(&self, response: &Value) -> Result<Outcome, ()> {
        let id = identity(response)?;
        if self.id.zip(id).is_some_and(|(a, b)| a != b)
            || response.get("object").is_some_and(|v| v != "response")
            || response.get("status").is_some_and(|v| v != "completed")
            || !response["incomplete_details"].is_null()
            || !response["error"].is_null()
            || (!response["output"].is_null() && !response["output"].is_array())
            || (id.is_none()
                && response.get("status").is_none()
                && !response["output"].is_array()
                && self.items.is_empty()
                && self.parts.is_empty())
        {
            return Err(());
        }
        let output = match response["output"].as_array() {
            Some(items) if !items.is_empty() => items.iter().try_fold(Output::Empty, |output, item| {
                Output::item(item).map(|kind| output.max(kind))
            })?,
            _ => self
                .items
                .values()
                .copied()
                .chain(
                    self.parts
                        .iter()
                        .filter_map(|((item, _), (output, _))| (!self.items.contains_key(item)).then_some(*output)),
                )
                .max()
                .unwrap_or_default(),
        };
        Ok(Outcome {
            output: Some(match output {
                Output::Text => "text",
                Output::NonText => "non_text",
                Output::Empty => "empty",
            }),
            ..Outcome::empty("completed")
        }
        .with_metadata(response))
    }
}

#[cfg(test)]
#[path = "responses/tests.rs"]
mod tests;
