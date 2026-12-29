//! Shared ACP tool-call presentation helpers.

use std::borrow::Cow;

use async_trait::async_trait;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_contracts::ToolError;
use trogonai_harness_contracts::{is_permission_denied, is_review_held};
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::trace_event;
use trogonai_harness_text::{is_model_safe, prefix_by_bytes};
use trogonai_harness_tooling::host_tool_runtime::{HostToolExecutor, HostToolRuntime};
use trogonai_harness_tooling::is_provider_search_alias;
use trogonai_harness_tooling::label::ActionInput;
use trogonai_harness_tooling::registry::Registry;
use trogonai_harness_tooling::subagent_label::{SubagentActionState, format_subagent_plain_action};
use trogonai_harness_types::{ToolCall, ToolName};

use crate::prompt::tool_identity_record::ToolIdentity;
use crate::server::ServerState;
use crate::wire::ToolCallMeta;
use crate::wire::{ToolCallKind, ToolCallStatus};

mod constants;
use constants::{ACP_TRACE_SCOPE, INTERNAL_TOOL_NAMES, MAX_UPDATE_CONTENT_BYTES, SHELL_OUTPUT_CUT_MARKER};

/// The tool name a client sees for a call, after provider-search aliasing.
#[must_use]
pub fn acp_tool_name(tool_name: &str) -> &str {
    if is_provider_search_alias(tool_name) {
        "web_search"
    } else {
        tool_name
    }
}

/// The kind a client is told a call to `tool_name` is.
#[must_use]
pub fn map_tool_kind(tool_name: &str) -> ToolCallKind {
    if is_provider_search_alias(tool_name) {
        return ToolCallKind::Search;
    }
    match tool_name {
        "glob_files" | "read_file" => ToolCallKind::Read,
        "grep_files" | "web_search" => ToolCallKind::Search,
        "web_fetch" => ToolCallKind::Fetch,
        "write_file" | "edit_file" => ToolCallKind::Edit,
        "shell" | "terminal" | "run_command" => ToolCallKind::Execute,
        "skill" | "install_skill" => ToolCallKind::Other,
        _ => ToolCallKind::Other,
    }
}

/// The title a client is given for `call`.
#[must_use]
pub fn describe_tool_title<'call>(registry: &Registry, call: &'call ToolCall) -> Cow<'call, str> {
    if registry.get(&call.name).is_some()
        && let Some(title) = format_subagent_plain_action(call, SubagentActionState::Identity)
    {
        return Cow::Owned(title);
    }
    if is_provider_search_alias(call.name.as_str()) {
        return Cow::Owned(
            ActionInput::new(registry, call)
                .plain_label()
                .unwrap_or_else(|_| call.name.to_string()),
        );
    }
    crate::prompt::tool_title::describe_tool_title(registry, call)
}

/// Whether `name` is one of the runtime's own discovery or bookkeeping tools rather
/// than work the person or model asked for.
#[must_use]
pub fn is_internal_tool_name(name: &str) -> bool {
    INTERNAL_TOOL_NAMES.contains(&name)
}

/// Host-facing identity and title for one tool call.
///
/// A name the registry knows is native, flagged internal when it is one of the runtime's own discovery
/// or bookkeeping tools. A name the registry does not know is an MCP call; `mcp_identity`, when
/// given, names the server and the tool's own name there and supplies the server's display
/// title when it offered a usable one.
#[must_use]
pub fn describe_tool_call<'call>(
    registry: &Registry,
    call: &'call ToolCall,
    mcp_identity: Option<&ToolIdentity>,
) -> (Cow<'call, str>, ToolCallMeta) {
    if registry.get(&call.name).is_some() || is_internal_tool_name(call.name.as_str()) {
        return (
            describe_tool_title(registry, call),
            ToolCallMeta::native(is_internal_tool_name(call.name.as_str())),
        );
    }
    if let Some(identity) = mcp_identity {
        let title = identity.title.clone().unwrap_or_else(|| identity.tool.clone());
        return (
            Cow::Owned(title),
            ToolCallMeta::mcp(identity.server.clone(), identity.tool.clone()),
        );
    }
    (describe_tool_title(registry, call), ToolCallMeta::default())
}

/// The tool registry history replay and live turns share for one connection.
#[must_use]
pub fn active_tool_registry<Transport>(state: &ServerState<Transport>, cfg: &LaunchConfig<Transport>) -> Registry {
    active_tool_set(state, cfg).registry
}

/// Which tools are advertised and dispatched for this connection.
#[must_use]
pub fn active_tool_set<Transport>(state: &ServerState<Transport>, cfg: &LaunchConfig<Transport>) -> ActiveToolSet {
    let connection = state.connection.borrow();
    if let Some(manifest) = connection.host_tools_manifest.as_ref() {
        let runtime = if connection.hosted.is_some() {
            HostToolRuntime::parse_hosted(Some(manifest), registry_only_executor())
        } else {
            HostToolRuntime::parse(Some(manifest), registry_only_executor())
        };
        let mut registry = Registry::new();
        if let Ok(runtime) = runtime
            && runtime.register_into(&mut registry).is_ok()
        {
            return ActiveToolSet { registry };
        }
    }
    if connection.hosted.is_some() || cfg!(target_arch = "wasm32") {
        return ActiveToolSet {
            registry: Registry::new(),
        };
    }
    if !cfg.allow_native_tools {
        return ActiveToolSet {
            registry: Registry::new(),
        };
    }
    // A turn adds `shell` to the launch's tools itself, so a replayed command
    // needs it here to be titled the way its live card was.
    let mut registry = cfg.active_tools().clone();
    if registry.get(&ToolName::from_static("shell")).is_none() {
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "shell is not Send/Sync, matching every other registry tool on this single-threaded host"
        )]
        let shell = std::sync::Arc::new(trogonai_harness_tools::shell::ShellTool::new());
        registry.register(shell).ok();
    }
    ActiveToolSet { registry }
}

/// What one turn runs with after host tools are resolved.
#[derive(Debug, Clone)]
pub struct ActiveToolSet {
    /// What dispatch and replay reach for.
    pub registry: Registry,
}

/// Applies the live and replay tool-call update content contract.
#[must_use]
pub fn tool_update_content_text<'output>(is_failure: bool, output: &'output str, tracer: &Tracer) -> &'output str {
    if !is_model_safe(output.as_bytes()) {
        trace_event!(
            tracer,
            ACP_TRACE_SCOPE,
            "tool_update_omitted",
            TraceContext::default(),
            "binary or non-utf8 output bytes={}",
            output.len()
        );
        return "binary or non-utf8 tool output omitted";
    }
    if is_failure && (is_permission_denied(output) || is_review_held(output)) {
        return output;
    }
    prefix_by_bytes(output, MAX_UPDATE_CONTENT_BYTES)
}

/// What a finished `shell` call's update shows: the snapshot fallback notice
/// on its own line when the result carries one, a line naming the session when
/// the command is still running, then what the command printed under the same
/// preview contract as other tools, marked when the preview or the shell cut it.
///
/// `None` unless `tool_name` is `shell` and `output` is a shell result, so the caller keeps the
/// generic preview.
#[must_use]
pub fn shell_update_content_text(tool_name: &str, output: &str, tracer: &Tracer) -> Option<String> {
    if !trogonai_harness_types::command_tool::is_shell_tool(tool_name) {
        return None;
    }
    let result: serde_json::Value = serde_json::from_str(output).ok()?;
    result.get("state")?.as_str()?;
    let printed = result.get("output_delta")?.as_str()?;
    let shell_cut = result
        .get("output_truncated")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let notice = result.get("notice").and_then(serde_json::Value::as_str);
    let running = running_session(&result);
    let preview = tool_update_content_text(false, printed, tracer);
    let cut = std::ptr::eq(preview.as_ptr(), printed.as_ptr()) && (shell_cut || preview.len() < printed.len());
    let mut text = String::new();
    if let Some(notice) = notice {
        text.push_str(notice);
        text.push('\n');
    }
    if let Some(session) = running {
        text.push_str(&still_running_text(session));
        text.push('\n');
    }
    text.push_str(preview);
    if cut {
        if !preview.is_empty() && !preview.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(SHELL_OUTPUT_CUT_MARKER);
    }
    Some(text)
}

/// The session a `shell` result says its command is still running under.
///
/// `None` for any other tool, a result that is not a shell observation, and a
/// command that ended.
#[must_use]
pub fn running_shell_session(tool_name: &str, output: &str) -> Option<String> {
    if !trogonai_harness_types::command_tool::is_shell_tool(tool_name) {
        return None;
    }
    let result: serde_json::Value = serde_json::from_str(output).ok()?;
    running_session(&result).map(str::to_owned)
}

/// Whether a shell result observes a run that has ended: a snapshot whose
/// `state` is no longer `running`. A refused or failed `interact`/`stop`
/// carries no snapshot, so it says nothing about the command it named.
#[must_use]
pub fn shell_run_ended(tool_name: &str, output: &str) -> bool {
    trogonai_harness_types::command_tool::is_shell_tool(tool_name)
        && serde_json::from_str::<serde_json::Value>(output)
            .ok()
            .and_then(|result| result.get("state")?.as_str().map(|state| state != "running"))
            .unwrap_or(false)
}

/// What a client is shown about a command that keeps running under `session`.
#[must_use]
pub fn still_running_text(session: &str) -> String {
    format!("Still running in the background as {session}.")
}

fn running_session(result: &serde_json::Value) -> Option<&str> {
    if result.get("state")?.as_str()? != "running" {
        return None;
    }
    result.get("session_id")?.as_str()
}

fn registry_only_executor() -> std::sync::Arc<dyn HostToolExecutor> {
    struct Unreachable;

    #[async_trait(?Send)]
    impl HostToolExecutor for Unreachable {
        async fn call(
            &self,
            _call_id: &trogonai_harness_types::ToolCallId,
            _name: &ToolName,
            _arguments_json: &str,
            _max_result_bytes: usize,
        ) -> Result<trogonai_harness_contracts::ToolOutcome, ToolError> {
            unreachable!("registry-only host tools are never executed here")
        }
    }

    std::sync::Arc::new(Unreachable)
}

/// Maps a persisted tool result to the status a replay frame carries.
#[must_use]
pub fn replay_tool_status(is_failure: bool, has_result: bool) -> ToolCallStatus {
    if !has_result {
        return ToolCallStatus::Pending;
    }
    if is_failure {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    }
}

#[cfg(test)]
mod tests;
