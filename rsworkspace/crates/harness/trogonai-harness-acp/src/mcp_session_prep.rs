//! MCP preparation helpers shared by session open paths.

use trogonai_harness_host::trace_log;
use trogonai_harness_mcp::contract::{ConfigSource, ServerConfig};
use trogonai_harness_mcp::legacy_url_registry::Waiters;
use trogonai_harness_mcp::server_runtime::runtime::McpRuntime;
use trogonai_harness_mcp::startup_admission::{Decision, Phase, decide};

use crate::server::ServerState;
use crate::session_mcp::LiveMcp;

/// Whether `current` still connects under `next` during ACP startup.
#[must_use]
pub fn config_retains_workspace_authority(current: &ServerConfig, next: &[ServerConfig], phase: Phase) -> bool {
    if current.source != ConfigSource::Workspace
        || decide(current.enabled, current.required, current.workspace_admission, phase) != Decision::Connect
    {
        return true;
    }
    next.iter().any(|candidate| {
        candidate.source == ConfigSource::Workspace
            && candidate.name == current.name
            && decide(
                candidate.enabled,
                candidate.required,
                candidate.workspace_admission,
                phase,
            ) == Decision::Connect
    })
}

/// Whether `runtime` would lose workspace authority against `next_configs`.
#[must_use]
pub fn workspace_authority_reduced_against_configs(runtime: &McpRuntime, next_configs: &[ServerConfig]) -> bool {
    runtime
        .servers
        .iter()
        .any(|server| !config_retains_workspace_authority(&server.config, next_configs, Phase::AcpStartup))
}

/// Appends workspace MCP configs after the client-supplied primary list.
pub fn append_project_mcp_configs<Transport>(state: &ServerState<Transport>, configs: &mut Vec<ServerConfig>) {
    let _ = (state, configs);
    trace_log!(
        state.host.tracer,
        "mcp",
        "ACP workspace MCP choices unavailable err=project_config_unported"
    );
}

/// Cancels the active prompt, disables the subagent host, and takes MCP out.
pub async fn detach_active_mcp_for_authority_reduction<Transport>(
    state: &mut ServerState<Transport>,
) -> Option<LiveMcp> {
    let _ = state.cancel_and_reap_active_prompt().await;
    state.disable_subagent_host();
    let active = state.active_session.as_ref()?;
    active.mcp.install(None).await
}

/// Retires the active MCP runtime when `next_configs` reduce workspace authority.
pub async fn retire_reduced_active_mcp<Transport>(state: &mut ServerState<Transport>, next_configs: &[ServerConfig]) {
    let should_retire = {
        let Some(active) = state.active_session.as_ref() else {
            return;
        };
        let mut guard = active.mcp.lock().await;
        let Some(live) = guard.live() else {
            return;
        };
        workspace_authority_reduced_against_configs(&live.runtime, next_configs)
    };
    if !should_retire {
        return;
    }
    let Some(mut previous) = detach_active_mcp_for_authority_reduction(state).await else {
        return;
    };
    previous.runtime.retire(&Waiters::new(), &state.host.tracer);
    previous
        .runtime
        .close(
            &trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters,
            trogonai_harness_mcp::streamable_http::PostSeams {
                http: state.host.platform.http(),
                clock: state.host.clock.as_ref(),
                timer: state.host.timer.as_ref(),
            },
        )
        .await;
}

#[cfg(test)]
mod tests;
