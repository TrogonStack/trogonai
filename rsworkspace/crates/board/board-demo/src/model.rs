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
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::post;
use serde_json::{Value, json};

/// The model id the agent is configured with.
pub const MODEL: &str = "demo/scripted";
/// The workspace file the model reads when it can.
pub const NOTES_FILE: &str = "NOTES.md";
/// What prefixes a run's nonce in the task text.
pub const NONCE_PREFIX: &str = "demo-run-";
/// What prefixes the codename in the notes file.
pub const CODENAME_LABEL: &str = "codename: ";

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

/// The SSE body of one streamed reply.
pub fn sse_body(reply: &Reply) -> String {
    let (delta, finish) = match reply {
        Reply::ReadNotes => {
            let arguments = json!({ "path": NOTES_FILE }).to_string();
            let call = json!({ "index": 0, "id": "call-read-notes", "type": "function",
                "function": { "name": "read_file", "arguments": arguments } });
            (json!({ "role": "assistant", "tool_calls": [call] }), "tool_calls")
        }
        Reply::Answer(text) => (json!({ "role": "assistant", "content": text }), "stop"),
    };
    let chunk = json!({ "choices": [{ "index": 0, "delta": delta }] });
    let end = json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": finish }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 } });
    format!("data: {chunk}\n\ndata: {end}\n\ndata: [DONE]\n\n")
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
    ([(header::CONTENT_TYPE, "text/event-stream")], sse_body(&reply))
}

#[cfg(test)]
mod tests;
