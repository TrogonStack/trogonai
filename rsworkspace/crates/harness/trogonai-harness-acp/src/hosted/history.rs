//! The host owns historical tool calls. Replaying one never grants permission to run it.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use trogonai_harness_images::{MAX_RESULT_FRAME_BYTES, MAX_TOOL_IMAGES, validate_image};
use trogonai_harness_tooling::host_tool_runtime::MAX_NAME_BYTES;
use trogonai_harness_types::{
    MAX_CONVERSATION_IDENTITY_BYTES, Message, ToolCall, ToolCallId, ToolImage, ToolName, ToolResultMemory, ToolStatus,
};

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "role",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum HistoryMessage {
    User {
        text: String,
    },
    Assistant {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<HistoryCall>,
    },
    Tool {
        tool_call_id: ToolCallId,
        name: ToolName,
        text: String,
        #[serde(default)]
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<ToolStatus>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<HistoryImage>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct HistoryCall {
    id: ToolCallId,
    name: ToolName,
    input: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input_json: Option<String>,
}

impl HistoryCall {
    fn into_call(self) -> Result<ToolCall, ()> {
        let arguments = match self.input_json {
            Some(raw) => {
                if serde_json::from_str::<Map<String, Value>>(&raw).map_err(|_| ())? != self.input {
                    return Err(());
                }
                raw
            }
            None => Value::Object(self.input).to_string(),
        };
        Ok(ToolCall::local(self.id, self.name, arguments))
    }

    fn from_call(call: &ToolCall) -> Result<Self, ()> {
        let input: Map<String, Value> = serde_json::from_str(&call.arguments_json).map_err(|_| ())?;
        // Chat Completions replays the argument string verbatim, including its whitespace.
        let compact = serde_json::to_string(&input).map_err(|_| ())?;
        Ok(Self {
            id: call.id.clone(),
            name: call.name.clone(),
            input,
            input_json: (compact != call.arguments_json).then(|| call.arguments_json.clone()),
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct HistoryImage {
    mime_type: String,
    data: String,
}

pub(super) fn decode(history: Vec<HistoryMessage>) -> Result<Vec<Message>, ()> {
    let messages = history
        .into_iter()
        .map(HistoryMessage::into_message)
        .collect::<Result<Vec<_>, _>>()?;
    validate(&messages)?;
    Ok(messages)
}

pub(crate) fn encode(messages: &[Message]) -> Result<Value, ()> {
    validate(messages)?;
    let history = messages
        .iter()
        .map(HistoryMessage::from_message)
        .collect::<Result<Vec<_>, _>>()?;
    serde_json::to_value(history).map_err(|_| ())
}

impl HistoryMessage {
    fn into_message(self) -> Result<Message, ()> {
        match self {
            Self::User { text } => Ok(Message::user(text)),
            Self::Assistant { text, tool_calls } => {
                let calls = tool_calls
                    .into_iter()
                    .map(HistoryCall::into_call)
                    .collect::<Result<_, _>>()?;
                Ok(Message::assistant(text, calls))
            }
            Self::Tool {
                tool_call_id,
                name,
                text,
                is_error,
                status,
                images,
            } => {
                let status = status.unwrap_or(if is_error {
                    ToolStatus::Error
                } else {
                    ToolStatus::Success
                });
                if is_error != (status != ToolStatus::Success) {
                    return Err(());
                }
                let size = text.len();
                let result = Message::tool_result(tool_call_id, name, text, status);
                if images.is_empty() {
                    return Ok(result);
                }
                let images = images
                    .into_iter()
                    .map(|image| ToolImage {
                        mime_type: image.mime_type,
                        data: image.data,
                    })
                    .collect();
                Ok(result.remembering(ToolResultMemory::inline(size, size, false).carrying(images)))
            }
        }
    }

    fn from_message(message: &Message) -> Result<Self, ()> {
        match message {
            Message::User { content, images } if images.is_empty() => Ok(Self::User { text: content.clone() }),
            Message::Assistant {
                content, tool_calls, ..
            } => Ok(Self::Assistant {
                text: content.clone(),
                tool_calls: tool_calls
                    .iter()
                    .map(HistoryCall::from_call)
                    .collect::<Result<_, _>>()?,
            }),
            Message::ToolResult {
                tool_call_id,
                tool_name,
                content,
                status,
                memory,
                ..
            } => Ok(Self::Tool {
                tool_call_id: tool_call_id.clone(),
                name: tool_name.clone(),
                text: content.clone(),
                is_error: *status != ToolStatus::Success,
                status: matches!(status, ToolStatus::Cancelled | ToolStatus::Denied).then_some(*status),
                images: memory
                    .iter()
                    .flat_map(|memory| memory.images())
                    .map(|image| HistoryImage {
                        mime_type: image.mime_type.clone(),
                        data: image.data.clone(),
                    })
                    .collect(),
            }),
            _ => Err(()),
        }
    }
}

fn validate(messages: &[Message]) -> Result<(), ()> {
    let mut remaining = messages.iter();
    while let Some(message) = remaining.next() {
        match message {
            Message::User { .. } => {}
            Message::Assistant {
                content, tool_calls, ..
            } if content.is_some() || !tool_calls.is_empty() => {
                let mut ids = HashSet::with_capacity(tool_calls.len());
                for call in tool_calls {
                    if !ids.insert(&call.id) || !valid_call(call) {
                        return Err(());
                    }
                    let Some(Message::ToolResult {
                        tool_call_id,
                        tool_name,
                        content,
                        memory,
                        ..
                    }) = remaining.next()
                    else {
                        return Err(());
                    };
                    if tool_call_id != &call.id
                        || tool_name != &call.name
                        || content.len() > super::MAX_HOSTED_RESULT_BYTES
                    {
                        return Err(());
                    }
                    if let Some(memory) = memory {
                        // The hosted wire has no local result store or truncation marker.
                        if memory.was_truncated() || memory.output().handle().is_some() {
                            return Err(());
                        }
                        validate_images(memory)?;
                    }
                }
            }
            _ => return Err(()),
        }
    }
    Ok(())
}

fn valid_call(call: &ToolCall) -> bool {
    let id = call.id.as_str();
    let name = call.name.as_str();
    id.len() <= MAX_CONVERSATION_IDENTITY_BYTES
        && !id.contains(char::is_whitespace)
        && !id.contains(char::is_control)
        && name.len() <= MAX_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        && call.provider_result().is_none()
        && call.arguments_are_wellformed()
}

fn validate_images(memory: &ToolResultMemory) -> Result<(), ()> {
    let images = memory.images();
    if memory.images_unavailable() || (memory.has_images() && images.is_empty()) || images.len() > MAX_TOOL_IMAGES {
        return Err(());
    }
    let mut remaining = MAX_RESULT_FRAME_BYTES;
    for image in images {
        remaining = remaining.checked_sub(image.data.len()).ok_or(())?;
        validate_image(&image.data, &image.mime_type).map_err(|_| ())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
