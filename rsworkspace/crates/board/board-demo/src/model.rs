//! A scripted OpenAI chat-completions model served on loopback, so the demo
//! needs no provider key and gives the same answer every run.
//!
//! It holds no copy of the task. It reads the run's nonce out of the prompt the
//! harness sends, so an answer that carries the nonce shows the task text made
//! the whole trip: Board, worker, ACP host, harness, model and back. When the
//! harness offers `read_file`, the first turn reads the workspace notes and the
//! answer quotes the codename found there.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::post;
use serde::Serialize;
use serde_json::Value;

use crate::constants::{CODENAME_LABEL, NONCE_PREFIX, NOTES_FILE};

/// What the model saw over the run, for the demo's report.
#[derive(Debug, Default, Clone)]
pub struct Seen {
    pub requests: usize,
    pub read_file_offered: bool,
    pub read_file_called: bool,
}

/// The model's next move for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    ReadNotes,
    Answer(String),
}

/// Decide the reply to one chat-completions request body.
pub fn reply(request: &Value) -> Reply {
    let messages = request["messages"].as_array().map(Vec::as_slice).unwrap_or_default();
    let offered = offers_read_file(request);
    let tool_result = messages
        .iter()
        .rev()
        .find(|message| message["role"] == "tool")
        .map(|message| text_of(&message["content"]));
    let Some(nonce) = messages
        .iter()
        .filter(|message| message["role"] == "user")
        .find_map(|message| find_token(&text_of(&message["content"]), NONCE_PREFIX))
    else {
        return Reply::Answer("I did not receive a demo task.".to_owned());
    };
    match tool_result {
        None if offered => Reply::ReadNotes,
        None => Reply::Answer(format!(
            "Task {NONCE_PREFIX}{nonce} is done. This agent build has no file tools, so {NOTES_FILE} was not read."
        )),
        Some(result) => match find_token(&result, CODENAME_LABEL) {
            Some(codename) => Reply::Answer(format!(
                "Task {NONCE_PREFIX}{nonce} is done. {NOTES_FILE} says the release codename is {codename}."
            )),
            None => Reply::Answer(format!(
                "Task {NONCE_PREFIX}{nonce} failed: {NOTES_FILE} had no codename."
            )),
        },
    }
}

fn offers_read_file(request: &Value) -> bool {
    request["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "read_file"))
}

/// The text of a message's content, a string or a list of text parts.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The word after the last `prefix` in `text`, up to whitespace or punctuation
/// other than `-` and `_`.
fn find_token(text: &str, prefix: &str) -> Option<String> {
    let start = text.rfind(prefix)? + prefix.len();
    let token: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (!token.is_empty()).then_some(token)
}

/// The arguments of the scripted `read_file` call.
#[derive(Serialize)]
struct ReadFileArguments<'a> {
    path: &'a str,
}

/// The function a streamed tool call names.
#[derive(Serialize)]
struct FunctionCall<'a> {
    name: &'a str,
    arguments: String,
}

/// One tool call in a streamed delta.
#[derive(Serialize)]
struct ToolCall<'a> {
    index: u32,
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    function: FunctionCall<'a>,
}

/// What one streamed chunk adds to the assistant message.
#[derive(Default, Serialize)]
struct Delta<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<ToolCall<'a>>,
}

/// One choice in a streamed chunk.
#[derive(Serialize)]
struct Choice<'a> {
    index: u32,
    delta: Delta<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finish_reason: Option<&'a str>,
}

/// The token counts the last chunk reports.
#[derive(Serialize)]
struct Usage {
    prompt_tokens: u32,
    completion_tokens: u32,
    total_tokens: u32,
}

/// One chat-completions stream chunk.
#[derive(Serialize)]
struct Chunk<'a> {
    choices: Vec<Choice<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<Usage>,
}

/// The SSE body of one streamed reply.
pub fn sse_body(reply: &Reply) -> Result<String> {
    let (delta, finish) = match reply {
        Reply::ReadNotes => {
            let arguments = serde_json::to_string(&ReadFileArguments { path: NOTES_FILE })?;
            let call = ToolCall {
                index: 0,
                id: "call-read-notes",
                kind: "function",
                function: FunctionCall {
                    name: "read_file",
                    arguments,
                },
            };
            let delta = Delta {
                role: Some("assistant"),
                tool_calls: vec![call],
                ..Delta::default()
            };
            (delta, "tool_calls")
        }
        Reply::Answer(text) => {
            let delta = Delta {
                role: Some("assistant"),
                content: Some(text),
                ..Delta::default()
            };
            (delta, "stop")
        }
    };
    let chunk = serde_json::to_string(&Chunk {
        choices: vec![Choice {
            index: 0,
            delta,
            finish_reason: None,
        }],
        usage: None,
    })?;
    let end = serde_json::to_string(&Chunk {
        choices: vec![Choice {
            index: 0,
            delta: Delta::default(),
            finish_reason: Some(finish),
        }],
        usage: Some(Usage {
            prompt_tokens: 1,
            completion_tokens: 1,
            total_tokens: 2,
        }),
    })?;
    Ok(format!("data: {chunk}\n\ndata: {end}\n\ndata: [DONE]\n\n"))
}

/// Serve the model on a loopback port. Returns its `/v1` base URL.
pub async fn serve(seen: Arc<Mutex<Seen>>) -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind the scripted model")?;
    let address = listener.local_addr()?;
    let router = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(seen);
    tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(format!("http://{address}/v1"))
}

async fn complete(State(seen): State<Arc<Mutex<Seen>>>, body: axum::body::Bytes) -> impl IntoResponse {
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let reply = reply(&request);
    if let Ok(mut seen) = seen.lock() {
        seen.requests += 1;
        seen.read_file_offered |= offers_read_file(&request);
        seen.read_file_called |= reply == Reply::ReadNotes;
    }
    match sse_body(&reply) {
        Ok(body) => ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response(),
    }
}

#[cfg(test)]
mod tests;
