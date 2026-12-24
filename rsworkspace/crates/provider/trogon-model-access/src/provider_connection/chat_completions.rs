//! Exact wire boundary for the managed OpenAI Chat Completions driver.

use axum::http::Uri;
use serde::{Deserialize, Serialize};

pub const BASE_URL: &str = "https://api.openai.com/v1";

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
    request.model == model
        && request.stream
        && request
            .stream_options
            .as_ref()
            .is_some_and(|options| options.include_usage)
        && limit.is_some_and(|value| value > 0)
        && other_limit_is_absent
        && !request.messages.is_empty()
        && request.messages.iter().all(|message| {
            matches!(
                message.role.as_str(),
                "developer" | "system" | "user" | "assistant" | "tool" | "function"
            ) && message.content.as_str().is_some_and(|text| !text.is_empty())
        })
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
        && response.usage.prompt_tokens + response.usage.completion_tokens == response.usage.total_tokens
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
        self.pending.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some((end, delimiter_len)) = event_end(&self.pending) {
            let raw = self.pending.drain(..end + delimiter_len).collect::<Vec<_>>();
            events.push(self.parse_event(raw)?);
        }
        Ok(events)
    }

    pub fn finish(&self) -> Result<(), StreamError> {
        if !self.pending.is_empty() || !self.terminal || !self.usage_seen || !self.done {
            return Err(StreamError::Incomplete);
        }
        Ok(())
    }

    fn parse_event(&mut self, raw: Vec<u8>) -> Result<StreamChunk, StreamError> {
        if self.done {
            return Err(StreamError::Event);
        }
        let text = std::str::from_utf8(&raw).map_err(|_| StreamError::Framing)?;
        let mut data = None;
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() {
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
        let data = data.ok_or(StreamError::Framing)?;
        if data == "[DONE]" {
            if !self.terminal {
                return Err(StreamError::Incomplete);
            }
            self.done = true;
            return Ok(StreamChunk {
                raw,
                content: None,
                finish_reason: None,
                usage: None,
                done: true,
            });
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
            return Ok(StreamChunk {
                raw,
                content: None,
                finish_reason: None,
                usage,
                done: false,
            });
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
        Ok(StreamChunk {
            raw,
            content,
            finish_reason: choice.finish_reason.clone(),
            usage,
            done: false,
        })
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
mod tests {
    use super::*;

    const MODEL: &str = "gpt-4.1-2025-04-14";

    #[test]
    fn derives_the_exact_chat_completions_endpoint_and_request() {
        assert_eq!(
            chat_completions_uri(BASE_URL).unwrap(),
            "https://api.openai.com/v1/chat/completions".parse::<Uri>().unwrap()
        );
        assert!(chat_completions_uri("https://api.openai.com").is_none());
        let body = serde_json::from_slice::<serde_json::Value>(
            &request_body(MODEL, "hello", 4096, OutputLimitField::MaxCompletionTokens).unwrap(),
        )
        .unwrap();
        assert_eq!(body["model"], MODEL);
        assert_eq!(
            body["messages"][0],
            serde_json::json!({"role":"user","content":"hello"})
        );
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_completion_tokens"], 4096);
        assert!(body.get("max_tokens").is_none());
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn validates_the_selected_output_limit_and_rejects_ambiguous_requests() {
        let valid = serde_json::json!({
            "model": MODEL,
            "messages": [{"role":"user","content":"hello"}],
            "stream": true,
            "max_completion_tokens": 4096,
            "stream_options": {"include_usage": true}
        });
        assert!(validate_request(
            &serde_json::to_vec(&valid).unwrap(),
            MODEL,
            OutputLimitField::MaxCompletionTokens
        ));
        for invalid in [
            serde_json::json!({"model":MODEL,"messages":[{"role":"user","content":"hello"}],"stream":false,"max_completion_tokens":4096}),
            serde_json::json!({"model":"other","messages":[{"role":"user","content":"hello"}],"stream":true,"max_completion_tokens":4096}),
            serde_json::json!({"model":MODEL,"messages":[],"stream":true,"max_completion_tokens":4096}),
            serde_json::json!({"model":MODEL,"messages":[{"role":"user","content":"hello"}],"stream":true,"max_tokens":4096}),
            serde_json::json!({"model":MODEL,"messages":[{"role":"other","content":"hello"}],"stream":true,"max_completion_tokens":4096}),
            serde_json::json!({"model":MODEL,"messages":[{"role":"user"}],"stream":true,"max_completion_tokens":4096}),
        ] {
            assert!(!validate_request(
                &serde_json::to_vec(&invalid).unwrap(),
                MODEL,
                OutputLimitField::MaxCompletionTokens
            ));
        }
    }

    #[test]
    fn verifies_a_finite_completion_with_exact_usage() {
        let valid = serde_json::json!({
            "id":"chatcmpl_fixture",
            "object":"chat.completion",
            "model":MODEL,
            "choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}
        });
        assert!(verify_probe(&serde_json::to_vec(&valid).unwrap(), MODEL, 16));
        for invalid in [
            serde_json::json!({"id":"chatcmpl_fixture","object":"chat.completion","model":MODEL,"choices":[],"usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}}),
            serde_json::json!({"id":"chatcmpl_fixture","object":"chat.completion","model":"other","choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}}),
            serde_json::json!({"id":"chatcmpl_fixture","object":"chat.completion","model":MODEL,"choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"length"}],"usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}}),
            serde_json::json!({"id":"chatcmpl_fixture","object":"chat.completion","model":MODEL,"choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":17,"total_tokens":21}}),
        ] {
            assert!(!verify_probe(&serde_json::to_vec(&invalid).unwrap(), MODEL, 16));
        }
    }

    #[test]
    fn validates_split_stream_events_and_requires_terminal_done() {
        let body = concat!(
            "data: {\"id\":\"chatcmpl_fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"gpt-4.1-2025-04-14\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"h\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl_fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"gpt-4.1-2025-04-14\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"i\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"id\":\"chatcmpl_fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"gpt-4.1-2025-04-14\",\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":1,\"total_tokens\":5}}\n\n",
            "data: [DONE]\n\n"
        );
        let mut validator = StreamValidator::new(MODEL);
        let mut events = Vec::new();
        for chunk in body.as_bytes().chunks(17) {
            events.extend(validator.push(chunk).unwrap());
        }
        validator.finish().unwrap();
        assert_eq!(events.len(), 4);
        assert_eq!(events[0].content.as_deref(), Some("h"));
        assert_eq!(events[1].content.as_deref(), Some("i"));
        assert_eq!(events[1].finish_reason.as_deref(), Some("stop"));
        assert!(events[3].done);
    }

    #[test]
    fn rejects_wrong_model_duplicate_done_and_incomplete_streams() {
        let mut wrong = StreamValidator::new(MODEL);
        assert_eq!(
            wrong.push(
                b"data: {\"id\":\"chatcmpl_fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"other\",\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":1,\"total_tokens\":5}}\n\n",
            ),
            Err(StreamError::Event)
        );
        let mut incomplete = StreamValidator::new(MODEL);
        incomplete
            .push(b"data: {\"id\":\"chatcmpl_fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"gpt-4.1-2025-04-14\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n")
            .unwrap();
        assert_eq!(incomplete.finish(), Err(StreamError::Incomplete));
    }
}
