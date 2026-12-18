//! Only a sealed Session completion can close the Messages stream successfully.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response, Sse, sse::Event};
use futures_util::{StreamExt, stream};
use serde::Serialize;
use tokio::sync::mpsc::Receiver;
use tokio_util::task::AbortOnDropHandle;
use trogonai_harness_gateway::{PRIMARY_MAX_OUTPUT_TOKENS, PRIMARY_MAX_TEXT_BYTES};
use uuid::Uuid;

use super::Update;

fn protected(body: impl IntoResponse) -> Response {
    ([("cache-control", "no-store"), ("x-should-retry", "false")], body).into_response()
}

type Frame = Result<Event, axum::Error>;

#[derive(Serialize)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "message")]
struct Message {
    id: String,
    role: &'static str,
    model: String,
    content: [Text<'static>; 0],
    stop_reason: Option<&'static str>,
    stop_sequence: Option<&'static str>,
    usage: Usage,
}

#[derive(Serialize)]
struct Text<'a> {
    r#type: &'static str,
    text: &'a str,
}

#[derive(Serialize)]
struct Stop {
    stop_reason: &'static str,
    stop_sequence: Option<&'static str>,
}

#[derive(Serialize)]
struct Problem {
    r#type: &'static str,
    message: &'static str,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Payload<'a> {
    MessageStart { message: Message },
    ContentBlockStart { index: u8, content_block: Text<'a> },
    ContentBlockDelta { index: u8, delta: Text<'a> },
    ContentBlockStop { index: u8 },
    MessageDelta { delta: Stop, usage: Usage },
    MessageStop,
    Error { error: Problem },
}

impl Payload<'_> {
    fn frame(self) -> Frame {
        let event = match &self {
            Self::MessageStart { .. } => "message_start",
            Self::ContentBlockStart { .. } => "content_block_start",
            Self::ContentBlockDelta { .. } => "content_block_delta",
            Self::ContentBlockStop { .. } => "content_block_stop",
            Self::MessageDelta { .. } => "message_delta",
            Self::MessageStop => "message_stop",
            Self::Error { .. } => "error",
        };
        Event::default().event(event).json_data(self)
    }

    fn failure() -> Self {
        Self::Error {
            error: Problem {
                r#type: "api_error",
                message: "The managed turn did not complete.",
            },
        }
    }
}

fn delta(text: &str) -> Frame {
    Payload::ContentBlockDelta {
        index: 0,
        delta: Text {
            r#type: "text_delta",
            text,
        },
    }
    .frame()
}

fn finish(input_tokens: u64, output_tokens: u64) -> Vec<Frame> {
    vec![
        Payload::ContentBlockStop { index: 0 }.frame(),
        Payload::MessageDelta {
            delta: Stop {
                stop_reason: "end_turn",
                stop_sequence: None,
            },
            usage: Usage {
                input_tokens,
                output_tokens,
            },
        }
        .frame(),
        Payload::MessageStop.frame(),
    ]
}

struct Turn {
    updates: Receiver<Update>,
    _producer: AbortOnDropHandle<()>,
    text: String,
}

impl Turn {
    async fn next(state: Option<Self>) -> Option<(Vec<Frame>, Option<Self>)> {
        let mut turn = state?;
        match turn.updates.recv().await {
            Some(Update::Text(piece))
                if !piece.is_empty() && piece.len() <= PRIMARY_MAX_TEXT_BYTES - turn.text.len() =>
            {
                turn.text.push_str(&piece);
                Some((vec![delta(&piece)], Some(turn)))
            }
            Some(Update::Complete {
                text,
                input_tokens,
                output_tokens,
            }) if text == turn.text
                && !text.trim().is_empty()
                && input_tokens > 0
                && (1..=PRIMARY_MAX_OUTPUT_TOKENS).contains(&output_tokens) =>
            {
                Some((finish(input_tokens, output_tokens), None))
            }
            _ => Some((vec![Payload::failure().frame()], None)),
        }
    }
}

pub(super) async fn response(
    model: String,
    id: Uuid,
    mut updates: Receiver<Update>,
    task: AbortOnDropHandle<()>,
) -> Response {
    let text = match updates.recv().await {
        Some(Update::Text(text)) if !text.is_empty() && text.len() <= PRIMARY_MAX_TEXT_BYTES => text,
        Some(Update::Denied) => {
            let error = Problem {
                r#type: "permission_error",
                message: "The managed turn is not permitted.",
            };
            return protected((StatusCode::FORBIDDEN, Json(Payload::Error { error })));
        }
        Some(Update::Complete { .. }) => {
            let error = Problem {
                r#type: "invalid_request_error",
                message: "The turn has already completed.",
            };
            return protected((StatusCode::CONFLICT, Json(Payload::Error { error })));
        }
        _ => return protected((StatusCode::BAD_GATEWAY, Json(Payload::failure()))),
    };
    let opening = stream::iter([
        Payload::MessageStart {
            message: Message {
                id: format!("msg_{}", id.simple()),
                role: "assistant",
                model,
                content: [],
                stop_reason: None,
                stop_sequence: None,
                usage: Usage {
                    input_tokens: 0,
                    output_tokens: 0,
                },
            },
        }
        .frame(),
        Payload::ContentBlockStart {
            index: 0,
            content_block: Text {
                r#type: "text",
                text: "",
            },
        }
        .frame(),
        delta(&text),
    ]);
    let turn = Turn {
        updates,
        _producer: task,
        text,
    };
    let following = stream::unfold(Some(turn), Turn::next).flat_map(stream::iter);
    protected(Sse::new(opening.chain(following)))
}

#[cfg(test)]
mod tests;
