//! Remembering which call saved the output a later read goes back for.
//!
//! The handle a `read_tool_result` call names means nothing to the person
//! watching, so the row names the call that saved it. Every surface that draws
//! such a row, live or replayed, builds the same map from the conversation in
//! order, which is what keeps a resumed session reading the way the live one
//! did. A source that is no longer in the conversation is simply absent, and the
//! row keeps its generic wording.

use std::collections::HashMap;

use serde_json::Value;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::{Message, ResolvedDisplayTarget, ToolCall, ToolCallId, ToolResultMemory};

use crate::Registry;
use crate::label::format_run_command_detail_bounded;
use crate::read_result_label;

mod constants;
use constants::{HANDLE_MARKERS, MAX_SOURCE_LABEL_BYTES, READ_TOOL};

/// The call that saved each handle, newest winning.
#[derive(Debug, Default, Clone)]
pub struct SavedOutputSources {
    labels: HashMap<String, String>,
}

impl SavedOutputSources {
    /// An empty map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records every handle `call`'s result saved, labelled by what `call` did.
    pub fn record(
        &mut self,
        registry: &Registry,
        workspace_root: &str,
        call: &ToolCall,
        content: &str,
        memory: Option<&ToolResultMemory>,
    ) {
        if call.name.as_str() == READ_TOOL {
            return;
        }
        let handles = saved_handles(content, memory);
        if handles.is_empty() {
            return;
        }
        let Some(label) = registry.saved_output_source_label(workspace_root, call) else {
            return;
        };
        for handle in handles {
            self.labels.insert(handle, label.clone());
        }
    }

    /// Records the results of a conversation, oldest first.
    pub fn record_conversation<'a>(
        &mut self,
        registry: &Registry,
        workspace_root: &str,
        exchanges: impl IntoIterator<Item = Exchange<'a>>,
    ) {
        let mut calls: HashMap<&ToolCallId, &ToolCall> = HashMap::new();
        for exchange in exchanges {
            match exchange {
                Exchange::Calls(requested) => {
                    calls.extend(requested.iter().map(|call| (&call.id, call)));
                }
                Exchange::Result {
                    call_id,
                    content,
                    memory,
                } => {
                    if let Some(call) = calls.get(call_id) {
                        self.record(registry, workspace_root, call, content, memory);
                    }
                }
            }
        }
    }

    /// What the row for `call` names, when it reads saved output.
    #[must_use]
    pub fn resolve(&self, call: &ToolCall) -> Option<ResolvedDisplayTarget> {
        if call.name.as_str() != READ_TOOL {
            return None;
        }
        let arguments = serde_json::from_str::<Value>(&call.arguments_json).ok()?;
        let source = read_result_label::requested_handle(&arguments)
            .and_then(|handle| self.labels.get(&handle))
            .map(String::as_str);
        read_result_label::display_target(&arguments, source).map(ResolvedDisplayTarget::new)
    }
}

/// One step of a conversation, as the map reads it.
#[derive(Debug, Clone, Copy)]
pub enum Exchange<'a> {
    /// Calls the model made.
    Calls(&'a [ToolCall]),
    /// What one of them produced.
    Result {
        /// The call it answers.
        call_id: &'a ToolCallId,
        /// The text the model was shown.
        content: &'a str,
        /// What was remembered beyond that text.
        memory: Option<&'a ToolResultMemory>,
    },
}

impl<'a> Exchange<'a> {
    /// The part of a message the map reads, when it has one.
    #[must_use]
    pub fn of(message: &'a Message) -> Option<Self> {
        match message {
            Message::Assistant { tool_calls, .. } => Some(Self::Calls(tool_calls)),
            Message::ToolResult {
                tool_call_id,
                content,
                memory,
                ..
            } => Some(Self::Result {
                call_id: tool_call_id,
                content,
                memory: memory.as_ref(),
            }),
            _ => None,
        }
    }
}

fn saved_handles(content: &str, memory: Option<&ToolResultMemory>) -> Vec<String> {
    let mut handles = Vec::new();
    if let Some(memory) = memory {
        handles.extend(memory.output().handle().map(str::to_owned));
        handles.extend(
            memory
                .command_output_replay()
                .and_then(|replay| replay.descriptor())
                .map(|descriptor| descriptor.handle.clone()),
        );
        handles.extend(memory.image_handle().map(str::to_owned));
    }
    for marker in HANDLE_MARKERS {
        if let Some(start) = content.find(marker).map(|at| at + marker.len())
            && let Some(length) = content[start..].find('"')
        {
            handles.push(content[start..start + length].to_owned());
        }
    }
    handles.sort();
    handles.dedup();
    handles
}

impl Registry {
    /// What a row calls the output this call saved: its command line, its
    /// target, or the tool's name when nothing better is known.
    #[must_use]
    pub fn saved_output_source_label(&self, workspace_root: &str, call: &ToolCall) -> Option<String> {
        if let Ok(Some(activity)) = self.run_command_activity(workspace_root, call) {
            return Some(activity.detail).filter(|detail| !detail.is_empty());
        }
        if trogonai_harness_contracts::is_captured_command_call(call.name.as_str(), &call.arguments_json)
            && let Ok(arguments) = serde_json::from_str::<Value>(&call.arguments_json)
            && let Some(command) = arguments.get("command").and_then(Value::as_str)
            && let Some(detail) = format_run_command_detail_bounded(command, workspace_root, MAX_SOURCE_LABEL_BYTES)
        {
            return Some(detail).filter(|detail| !detail.is_empty());
        }
        let raw = match (
            self.get(&call.name),
            serde_json::from_str::<Value>(&call.arguments_json).ok(),
        ) {
            (Some(tool), Some(arguments)) => {
                let presentation = tool.presentation_for(&arguments);
                presentation.label_value(&arguments).map(str::to_owned)
            }
            _ => None,
        }
        .unwrap_or_else(|| call.name.as_str().to_owned());
        let safe = TerminalSafe::encode(raw.trim().as_bytes(), MAX_SOURCE_LABEL_BYTES);
        Some(safe.into_string()).filter(|label| !label.is_empty())
    }
}

#[cfg(test)]
mod tests;
