//! Exact wire boundary for the managed OpenAI Chat Completions driver.

mod constants;

use axum::http::Uri;
use serde::{Deserialize, Serialize};

pub use constants::BASE_URL;
use constants::MAX_RAW_EVENT_BYTES;

/// The output-token field is selected by the admitted connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputLimitField {
    MaxTokens,
    MaxCompletionTokens,
}

pub fn chat_completions_uri(base_url: &str) -> Option<Uri> {
    (base_url == BASE_URL)
        .then(|| format!("{BASE_URL}/chat/completions").parse().ok())
        .flatten()
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    messages: [Message<'a>; 1],
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
}

pub fn request_body(
    model: &str,
    text: &str,
    output_limit: u64,
    field: OutputLimitField,
) -> serde_json::Result<Vec<u8>> {
    request(model, text, true, output_limit, field, true)
}

pub fn probe_request(model: &str, output_limit: u8, field: OutputLimitField) -> serde_json::Result<Vec<u8>> {
    request(model, "Reply with OK.", false, u64::from(output_limit), field, false)
}

fn request(
    model: &str,
    text: &str,
    stream: bool,
    output_limit: u64,
    field: OutputLimitField,
    include_usage: bool,
) -> serde_json::Result<Vec<u8>> {
    let (max_tokens, max_completion_tokens) = match field {
        OutputLimitField::MaxTokens => (Some(output_limit), None),
        OutputLimitField::MaxCompletionTokens => (None, Some(output_limit)),
    };
    serde_json::to_vec(&Request {
        model,
        messages: [Message {
            role: "user",
            content: text,
        }],
        stream,
        max_tokens,
        max_completion_tokens,
        stream_options: include_usage.then_some(StreamOptions { include_usage: true }),
    })
}

#[derive(Deserialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    stream: bool,
    max_tokens: Option<u64>,
    max_completion_tokens: Option<u64>,
    stream_options: Option<ChatStreamOptions>,
    n: Option<u64>,
}

#[derive(Deserialize)]
struct ChatStreamOptions {
    include_usage: bool,
}

#[derive(Deserialize)]
struct ChatMessage {
    role: String,
    content: serde_json::Value,
}

pub fn validate_request(bytes: &[u8], model: &str, output_limit: OutputLimitField) -> bool {
    let Ok(request) = serde_json::from_slice::<ChatRequest>(bytes) else {
        return false;
    };
    let limit = match output_limit {
        OutputLimitField::MaxTokens => request.max_tokens,
        OutputLimitField::MaxCompletionTokens => request.max_completion_tokens,
    };
    let other_limit_is_absent = match output_limit {
        OutputLimitField::MaxTokens => request.max_completion_tokens.is_none(),
        OutputLimitField::MaxCompletionTokens => request.max_tokens.is_none(),
    };
    let [message] = request.messages.as_slice() else {
        return false;
    };
    request.model == model
        && request.stream
        // The stream validator accepts a single choice.
        && request.n.is_none_or(|choices| choices == 1)
        && request
            .stream_options
            .as_ref()
            .is_some_and(|options| options.include_usage)
        && limit.is_some_and(|value| value > 0)
        && other_limit_is_absent
        && message.role == "user"
        && message.content.as_str().is_some_and(|text| !text.is_empty())
}

#[derive(Deserialize)]
struct ProbeResponse {
    id: String,
    object: String,
    model: String,
    choices: Vec<ProbeChoice>,
    usage: ProbeUsage,
}

#[derive(Deserialize)]
struct ProbeChoice {
    index: u32,
    message: ProbeMessage,
    finish_reason: String,
}

#[derive(Deserialize)]
struct ProbeMessage {
    role: String,
    content: String,
}

#[derive(Deserialize)]
struct ProbeUsage {
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
}

pub fn verify_probe(bytes: &[u8], expected_model: &str, max_output_tokens: u8) -> bool {
    let Ok(response) = serde_json::from_slice::<ProbeResponse>(bytes) else {
        return false;
    };
    let [choice] = response.choices.as_slice() else {
        return false;
    };
    response.id.is_ascii()
        && !response.id.is_empty()
        && response.object == "chat.completion"
        && response.model == expected_model
        && choice.index == 0
        && choice.message.role == "assistant"
        && !choice.message.content.trim().is_empty()
        && choice.finish_reason == "stop"
        && response.usage.prompt_tokens > 0
        && response.usage.completion_tokens > 0
        && response.usage.completion_tokens <= u64::from(max_output_tokens)
        && response
            .usage
            .prompt_tokens
            .checked_add(response.usage.completion_tokens)
            == Some(response.usage.total_tokens)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamChunk {
    pub raw: Vec<u8>,
    pub content: Option<String>,
    pub finish_reason: Option<String>,
    pub usage: Option<TokenUsage>,
    pub done: bool,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StreamError {
    #[error("the Chat Completions stream has invalid SSE framing")]
    Framing,
    #[error("the Chat Completions stream has invalid event data")]
    Event,
    #[error("the Chat Completions stream ended before its terminal event")]
    Incomplete,
}

pub struct StreamValidator {
    model: String,
    pending: Vec<u8>,
    id: Option<String>,
    terminal: bool,
    usage_seen: bool,
    done: bool,
}

impl StreamValidator {
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_owned(),
            pending: Vec::new(),
            id: None,
            terminal: false,
            usage_seen: false,
            done: false,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<StreamChunk>, StreamError> {
        let mut events = Vec::new();
        let mut bytes = bytes;
        loop {
            while let Some((end, delimiter_len)) = event_end(&self.pending) {
                let raw = take_event(&mut self.pending, end, delimiter_len)?;
                if let Some(event) = self.parse_event(raw)? {
                    events.push(event);
                }
            }
            if bytes.is_empty() {
                return Ok(events);
            }
            let remaining = MAX_RAW_EVENT_BYTES.saturating_sub(self.pending.len());
            if remaining == 0 {
                return Err(StreamError::Framing);
            }
            let take = bytes.len().min(remaining);
            self.pending.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
        }
    }

    pub fn finish(&self) -> Result<(), StreamError> {
        if !self.pending.is_empty() || !self.terminal || !self.usage_seen || !self.done {
            return Err(StreamError::Incomplete);
        }
        Ok(())
    }

    fn parse_event(&mut self, raw: Vec<u8>) -> Result<Option<StreamChunk>, StreamError> {
        if self.done {
            return Err(StreamError::Event);
        }
        let text = std::str::from_utf8(&raw).map_err(|_| StreamError::Framing)?;
        let mut data = None;
        let mut comment = false;
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            if line.starts_with(':') {
                comment = true;
                continue;
            }
            let Some(value) = line.strip_prefix("data:") else {
                return Err(StreamError::Framing);
            };
            if data.is_some() {
                return Err(StreamError::Framing);
            }
            data = Some(value.strip_prefix(' ').unwrap_or(value));
        }
        let Some(data) = data else {
            return if comment { Ok(None) } else { Err(StreamError::Framing) };
        };
        if data == "[DONE]" {
            if !self.terminal {
                return Err(StreamError::Incomplete);
            }
            self.done = true;
            return Ok(Some(StreamChunk {
                raw,
                content: None,
                finish_reason: None,
                usage: None,
                done: true,
            }));
        }
        let event: WireChunk = serde_json::from_str(data).map_err(|_| StreamError::Event)?;
        if event.object != "chat.completion.chunk"
            || event.id.is_empty()
            || event.model != self.model
            || event.id.as_bytes().iter().any(|byte| !byte.is_ascii())
        {
            return Err(StreamError::Event);
        }
        if let Some(id) = &self.id {
            if id != &event.id {
                return Err(StreamError::Event);
            }
        } else {
            self.id = Some(event.id.clone());
        }
        let usage = event
            .usage
            .map(|usage| {
                (usage.prompt_tokens > 0
                    && usage.completion_tokens > 0
                    && usage.prompt_tokens.checked_add(usage.completion_tokens) == Some(usage.total_tokens))
                .then_some(TokenUsage {
                    prompt_tokens: usage.prompt_tokens,
                    completion_tokens: usage.completion_tokens,
                    total_tokens: usage.total_tokens,
                })
                .ok_or(StreamError::Event)
            })
            .transpose()?;
        if usage.is_some() {
            if self.usage_seen || !event.choices.is_empty() || !self.terminal {
                return Err(StreamError::Event);
            }
            self.usage_seen = true;
        }
        let Some(choice) = event.choices.as_slice().first() else {
            if usage.is_none() || !self.terminal {
                return Err(StreamError::Event);
            }
            return Ok(Some(StreamChunk {
                raw,
                content: None,
                finish_reason: None,
                usage,
                done: false,
            }));
        };
        if self.terminal {
            return Err(StreamError::Event);
        }
        if event.choices.len() != 1 || choice.index != 0 {
            return Err(StreamError::Event);
        }
        let content = choice.delta.content.clone();
        if let Some(role) = &choice.delta.role
            && role != "assistant"
        {
            return Err(StreamError::Event);
        }
        if let Some(reason) = &choice.finish_reason {
            if !matches!(
                reason.as_str(),
                "stop" | "length" | "content_filter" | "tool_calls" | "function_call"
            ) {
                return Err(StreamError::Event);
            }
            self.terminal = true;
        }
        Ok(Some(StreamChunk {
            raw,
            content,
            finish_reason: choice.finish_reason.clone(),
            usage,
            done: false,
        }))
    }
}

fn event_end(bytes: &[u8]) -> Option<(usize, usize)> {
    let lf = bytes.windows(2).position(|window| window == b"\n\n");
    let crlf = bytes.windows(4).position(|window| window == b"\r\n\r\n");
    match (lf, crlf) {
        (Some(lf), Some(crlf)) if crlf <= lf => Some((crlf, 4)),
        (Some(lf), _) => Some((lf, 2)),
        (None, Some(crlf)) => Some((crlf, 4)),
        (None, None) => None,
    }
}

fn take_event(pending: &mut Vec<u8>, end: usize, delimiter_len: usize) -> Result<Vec<u8>, StreamError> {
    let event_len = end + delimiter_len;
    if event_len > MAX_RAW_EVENT_BYTES {
        return Err(StreamError::Framing);
    }
    Ok(pending.drain(..event_len).collect())
}

#[derive(Deserialize)]
struct WireChunk {
    id: String,
    object: String,
    model: String,
    choices: Vec<WireChoice>,
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireChoice {
    index: u32,
    delta: WireDelta,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct WireDelta {
    role: Option<String>,
    content: Option<String>,
}

#[derive(Deserialize)]
struct WireUsage {
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
}

#[cfg(test)]
mod tests;
