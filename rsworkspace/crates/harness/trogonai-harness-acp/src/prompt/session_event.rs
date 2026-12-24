//! ACP formatting of the shared observation contract.

use trogonai_harness_output::session_event::SessionEvent;
use trogonai_harness_types::ToolOutcomeKind;

use super::text::strip_ansi;
use super::tool_kind::{acp_tool_name, map_tool_kind};
use crate::tool_call_presentation::is_internal_tool_name;
use crate::wire::{ToolCallMeta, ToolCallStatus, Update};

#[derive(Default)]
pub(super) enum ToolResult<'a> {
    #[default]
    Original,
    Omitted,
    Text(&'a str),
}

impl<'a> From<Option<&'a str>> for ToolResult<'a> {
    fn from(text: Option<&'a str>) -> Self {
        text.map_or(Self::Omitted, Self::Text)
    }
}

/// Consumer-specific presentation that is deliberately absent from source events.
#[derive(Default)]
pub(super) struct Presentation<'a> {
    pub message_id: &'a str,
    pub tool_title: &'a str,
    pub tool_meta: Option<&'a ToolCallMeta>,
    pub command_result_json: Option<&'a str>,
    pub tool_result: ToolResult<'a>,
}

/// Says `event` as the update a client is sent and hands it to `send`, or
/// returns `None` for an event a client is not told about.
///
/// The update borrows text this function cleans up first, so it is lent to
/// `send` rather than returned.
pub(super) fn project<Sent>(
    event: &SessionEvent,
    presentation: &Presentation<'_>,
    send: impl FnOnce(&Update<'_>) -> Sent,
) -> Option<Sent> {
    match event {
        SessionEvent::TextChunk { text, .. } => Some(send(&Update::AgentMessageChunk {
            message_id: presentation.message_id,
            text: &strip_ansi(text),
        })),
        SessionEvent::ReasoningChunk { text } => Some(send(&Update::AgentThoughtChunk {
            message_id: presentation.message_id,
            text,
        })),
        SessionEvent::ToolStarted {
            call_id,
            tool_name,
            arguments_json,
        } => {
            let masked = arguments_json.as_deref().map(|arguments| {
                trogonai_harness_agent::execution_memory::redacted_arguments_json(tool_name.as_str(), arguments)
            });
            let parsed = masked
                .as_deref()
                .and_then(|arguments| serde_json::from_str(arguments).ok());
            let native;
            let meta = if let Some(meta) = presentation.tool_meta {
                meta
            } else {
                native = ToolCallMeta::native(is_internal_tool_name(tool_name.as_str()));
                &native
            };
            Some(send(&Update::ToolCallAnnounced {
                tool_call_id: call_id.as_str(),
                name: acp_tool_name(tool_name.as_str()),
                title: presentation.tool_title,
                kind: map_tool_kind(tool_name),
                status: ToolCallStatus::Pending,
                raw_input: parsed.as_ref(),
                meta,
            }))
        }
        SessionEvent::ToolOutput {
            call_id: Some(id),
            text,
        } => {
            let plain = text.as_deref().map(strip_ansi);
            Some(send(&Update::ToolCallChanged {
                tool_call_id: id.as_str(),
                status: ToolCallStatus::InProgress,
                content_text: plain.as_deref(),
                command_result_json: None,
            }))
        }
        SessionEvent::ToolFinished {
            call_id,
            outcome,
            result,
        } => Some(send(&Update::ToolCallChanged {
            tool_call_id: call_id.as_str(),
            status: if *outcome == ToolOutcomeKind::Completed {
                ToolCallStatus::Completed
            } else {
                ToolCallStatus::Failed
            },
            content_text: match presentation.tool_result {
                ToolResult::Original => result.as_deref(),
                ToolResult::Omitted => None,
                ToolResult::Text(text) => Some(text),
            },
            command_result_json: presentation.command_result_json,
        })),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
