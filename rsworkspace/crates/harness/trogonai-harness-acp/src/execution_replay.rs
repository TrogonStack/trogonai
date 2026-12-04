//! Structured execution-memory replay for ACP history.

use serde_json::Value;
use trogonai_harness_agent::execution_memory::redacted_arguments_json;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_tooling::saved_output_sources::{Exchange, SavedOutputSources};
use trogonai_harness_types::ToolCall;
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::persisted_result::PersistedToolResult;
#[cfg(test)]
use trogonai_harness_types::persisted_result::PersistedToolStatus;

use crate::prompt::tool_identity_record::Record;
use crate::server::ServerState;
use crate::tool_call_presentation::{
    acp_tool_name, describe_tool_call, map_tool_kind, replay_tool_status, shell_update_content_text,
    tool_update_content_text,
};
use crate::wire::ToolCallMeta;
use crate::wire::{ToolCallKind, ToolCallStatus};

/// One tool call frame in a replay plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayToolCall {
    /// The call id on the wire.
    pub id: String,
    /// The public tool name.
    pub name: String,
    /// What the client shows beside the call.
    pub title: String,
    /// The icon family for the call.
    pub kind: ToolCallKind,
    /// Where the call ended, or pending when no result survived.
    pub status: ToolCallStatus,
    /// Masked arguments for display.
    pub raw_input: Option<Value>,
    /// Result text clipped like a live tool update.
    pub content_text: Option<String>,
    /// Host-facing identity, so a client can tell native, internal, and MCP
    /// calls apart without matching on the name.
    pub meta: ToolCallMeta,
}

/// One assistant-text or tool-call step in replay order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayFrame {
    /// Assistant text that preceded tool calls in the step.
    AssistantText(String),
    /// One tool call announcement (and optional terminal update).
    ToolCall(Box<ReplayToolCall>),
}

/// Maps persisted execution memory onto the frame sequence the live path emits.
#[must_use]
pub fn plan_execution_replay<Transport>(
    state: &ServerState<Transport>,
    cfg: &LaunchConfig<Transport>,
    execution: &ExecutionMemory,
) -> Vec<ReplayFrame> {
    plan_execution_replay_with(state, cfg, execution, &mut SavedOutputSources::new())
}

/// [`plan_execution_replay`] continuing from the saved outputs earlier turns
/// produced, so a read names the command that saved what it goes back for even
/// when that command ran in another turn.
#[must_use]
pub fn plan_execution_replay_with<Transport>(
    state: &ServerState<Transport>,
    cfg: &LaunchConfig<Transport>,
    execution: &ExecutionMemory,
    sources: &mut SavedOutputSources,
) -> Vec<ReplayFrame> {
    if execution.is_empty() {
        return Vec::new();
    }
    let tool_registry = crate::tool_call_presentation::active_tool_registry(state, cfg);
    let tracer = &state.host.tracer;
    let empty_record = Record::new();
    let borrowed_record = state
        .active_session
        .as_ref()
        .map(|active| active.tool_identity_record.borrow());
    let identities = borrowed_record.as_deref().unwrap_or(&empty_record);
    let mut frames = Vec::new();
    for step in &execution.tool_steps {
        if let Some(assistant) = step.assistant.as_deref().filter(|text| !text.is_empty()) {
            frames.push(ReplayFrame::AssistantText(assistant.to_owned()));
        }
        let mut matched = vec![false; step.tool_results.len()];
        for call in &step.tool_calls {
            let result = step.tool_results.iter().enumerate().find_map(|(index, result)| {
                if result.call == call.id {
                    matched[index] = true;
                    Some(result)
                } else {
                    None
                }
            });
            let named = sources.resolve(call).map(|target| call.clone().displayed_as(target));
            frames.push(ReplayFrame::ToolCall(Box::new(plan_tool_call_frame(
                &tool_registry,
                named.as_ref().unwrap_or(call),
                result,
                tracer,
                identities,
            ))));
        }
        sources.record_conversation(
            &tool_registry,
            "",
            std::iter::once(Exchange::Calls(&step.tool_calls)).chain(step.tool_results.iter().map(|result| {
                Exchange::Result {
                    call_id: &result.call,
                    content: &result.output,
                    memory: Some(&result.memory),
                }
            })),
        );
        for (index, result) in step.tool_results.iter().enumerate() {
            if matched[index] {
                continue;
            }
            let call = ToolCall::local(result.call.clone(), result.tool_name.clone(), "{}".to_owned());
            frames.push(ReplayFrame::ToolCall(Box::new(plan_tool_call_frame(
                &tool_registry,
                &call,
                Some(result),
                tracer,
                identities,
            ))));
        }
    }
    frames
}

fn plan_tool_call_frame(
    registry: &trogonai_harness_tooling::registry::Registry,
    call: &ToolCall,
    result: Option<&PersistedToolResult>,
    tracer: &trogonai_harness_host::trace::Tracer,
    identities: &Record,
) -> ReplayToolCall {
    let name = acp_tool_name(call.name.as_str()).to_owned();
    let mcp_identity = identities.lookup(call.name.as_str());
    let (title, meta) = describe_tool_call(registry, call, mcp_identity);
    let title = title.into_owned();
    let masked = redacted_arguments_json(call.name.as_str(), call.arguments_json.as_str());
    let raw_input = serde_json::from_str::<Value>(&masked).ok();
    let (status, content_text) = if let Some(result) = result {
        let is_failure = !result.status.succeeded();
        let content = if result.output.is_empty() {
            None
        } else {
            Some(
                shell_update_content_text(call.name.as_str(), &result.output, tracer)
                    .unwrap_or_else(|| tool_update_content_text(is_failure, &result.output, tracer).to_owned()),
            )
        };
        (replay_tool_status(is_failure, true), content)
    } else {
        (ToolCallStatus::Pending, None)
    };
    ReplayToolCall {
        id: call.id.as_str().to_owned(),
        name,
        title,
        kind: map_tool_kind(call.name.as_str()),
        status,
        raw_input,
        content_text,
        meta,
    }
}

#[cfg(test)]
mod tests;
