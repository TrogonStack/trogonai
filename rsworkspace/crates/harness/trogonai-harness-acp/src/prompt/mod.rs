//! Running one turn for an ACP client.

pub mod agent_config;
pub mod cache_keepalive;
pub mod client_system_prompt;
pub mod committed_files;
pub mod context;
pub mod context_compaction;
pub mod dynamic_mcp;
pub mod elicitation_binding;
pub mod elicitation_message;
pub mod elicitation_responder;
pub mod elicitation_url_id;
pub mod gateway_refresh;
pub mod gateway_tools;
pub mod handle_prompt;
pub mod history_summary;
pub mod history_turn;
pub mod host_tools;
pub(crate) mod hosted_call;
pub mod image_admission;
pub mod image_capture;
#[cfg(test)]
mod image_prompt_tests;
pub mod input;
pub mod mcp_bridge;
mod mcp_catalog;
#[cfg(test)]
pub(crate) mod mcp_catalog_tests;
pub mod mcp_definition;
pub mod mcp_runtime_adapter;
pub mod operation;
pub mod permission_option;
pub mod permission_request;
pub mod progress;
pub mod project_context;
pub mod prompt_failure;
mod prompt_hook_caller;
pub mod prompter;
pub mod push_sinks;
pub mod reasoning;
pub mod recovery_checkpoint;
pub mod runtime_deps;
mod session_event;
pub mod session_history;
pub mod skill_call;
pub mod subagent_child;
pub mod subagent_host;
pub mod subagent_progress_sink;
pub mod subagent_provider;
pub mod subagent_registry;
pub mod subagent_status_renderer;
#[cfg(test)]
pub(crate) mod subagent_test_support;
#[cfg(test)]
mod subagent_turn_wiring;
pub mod terminal_lease;
pub mod text;
pub mod title_task;
pub mod tool_admission;
pub mod tool_arguments;
pub mod tool_display;
pub mod tool_execution;
pub mod tool_identity_record;
pub mod tool_kind;
pub mod tool_machine;
pub mod tool_outcome;
pub mod tool_permission;
pub mod tool_title;
pub mod tool_update;
pub mod tool_world;
pub mod trace_context;
#[cfg(test)]
mod usage_prompt_tests;
pub mod web_progress;

#[cfg(test)]
pub(crate) mod test_support;

use crate::jsonrpc::{RpcError, error_code};

/// What a client is told when it prompts a connection with no session open.
///
/// A function rather than a constant because the message is owned text; there
/// is exactly one wording, and it is here so every refusal reads the same.
#[must_use]
pub fn no_active_session_rpc_error() -> RpcError {
    RpcError::new(error_code::INVALID_PARAMS, "No active session")
}

/// How a turn ended, from the client's point of view.
pub use crate::prompt_seam::TerminalOutcome;

impl TerminalOutcome {
    /// The outcome of prompting a connection with no session open.
    #[must_use]
    pub fn no_active_session() -> Self {
        Self::RpcError(no_active_session_rpc_error())
    }
}

#[cfg(test)]
mod tests;
