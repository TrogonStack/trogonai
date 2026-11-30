//! The headless `trogonai-agent ask` runner: option parsing, the ask context, the agent
//! runtime seams, the MCP and terminal bridges, and the output presenters.

pub mod run;

pub mod bridge;

pub mod presenter;

pub mod agent_deps;

mod context_compaction;
mod terminal_lease;

mod tool_machine;

mod tool_world;

mod subagent_child;

mod subagent_host;

pub mod subagent_provider;

#[cfg(test)]
mod subagent_executor;
mod subagent_progress_sink;

mod subagent_status_renderer;

pub mod subagent_registry;

mod loaded_files;
mod tool_records;

pub mod mcp_bridge;
pub mod question_asker;

pub mod mcp_runtime_adapter;

pub mod mcp_reload;
pub mod mcp_seams;

mod final_verification;
mod task_contract_tool;
mod tool_permission;

mod model_call_counter;
mod skill_call;

mod title_task;

#[cfg(any(test, feature = "test-support"))]
pub mod test_fixtures;

/// A command shell tests can name without asking this machine's account.
#[cfg(any(test, feature = "test-support"))]
pub fn fixed_command_shell_for_test() -> trogonai_harness_permissions::CommandShell {
    trogonai_harness_permissions::CommandShell::new(
        Some(std::path::PathBuf::from("/bin/bash")),
        trogonai_harness_permissions::command_effect::TargetOs::current(),
    )
}
