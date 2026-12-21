//! Workspace roster changes: reconcile, revoke, drain, and pending queries.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use trogonai_harness_text::TerminalSafe;

use crate::contract::{ConfigSource, WorkspaceAdmission};
use crate::elicitation::Capabilities;
use crate::health::{AuthenticationState, ConnectionState};
use crate::project_config::{WorkspaceDiagnostic, same_server_config};
use crate::server_runtime::catalog::{DiscoveryState, McpServerConfig, ServerState};
use crate::server_runtime::discovery_pass::{DiscoveryFailureError, DiscoveryRun};
use crate::server_runtime::health_snapshot::server_config_facts;
pub use crate::server_runtime::reload_guard::ReloadGuard;
use crate::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use crate::server_runtime::server::{LegacyUrlWaiters, McpServer, Shutdown};
use crate::server_runtime::server_config_facts::ServerConfigFacts;
use crate::server_runtime::server_health::health_failure_for_state;
use crate::startup_admission::{Decision, Phase, decide};
use crate::streamable_http::PostSeams;
use crate::tool_subscription::SubscriptionState;

/// What [`reconcile`] receives from a freshly parsed workspace.
#[derive(Debug, Default)]
pub struct ReconcileCandidate {
    /// Servers built from the new configuration.
    pub servers: Vec<McpServer>,
    /// Parse problems carried alongside the configs.
    pub diagnostics: Vec<WorkspaceDiagnostic>,
}

/// Why reconciliation stopped before finishing.
#[derive(Debug, thiserror::Error)]
pub enum ReconcileError {
    /// Whoever asked gave up.
    #[error("reconciliation was cancelled")]
    Cancelled,
    /// The runtime is going away.
    #[error("the MCP runtime is retiring")]
    RuntimeRetired,
    /// A required server did not start and the caller asked to keep the old roster.
    #[error("{0}")]
    RequiredFailure(String),
    /// One of the servers could not be connected during reconciliation.
    #[error(transparent)]
    Connect(#[from] DiscoveryFailureError),
}

fn configured_workspace(config: &McpServerConfig) -> bool {
    config.source == ConfigSource::Workspace && config.workspace_admission == Some(WorkspaceAdmission::Approved)
}

fn server_reusable(existing: &McpServer, next: &McpServerConfig) -> bool {
    same_server_config(&existing.config, next)
        && existing.is_published()
        && existing.state == ServerState::Ready
        && existing.connection.transport.is_connected()
}

fn authentication_state(server: &McpServer) -> AuthenticationState {
    if server.has_challenge() {
        AuthenticationState::Required
    } else if server.has_credentials() {
        AuthenticationState::Configured
    } else {
        AuthenticationState::None
    }
}

fn connection_state(state: ServerState) -> ConnectionState {
    match state {
        ServerState::Ready => ConnectionState::Ready,
        ServerState::Failed => ConnectionState::Failed,
        ServerState::Disabled => ConnectionState::Disabled,
        ServerState::Disconnected => ConnectionState::Disconnected,
    }
}

fn terminal_safe_name(name: &str) -> String {
    TerminalSafe::encode(name.as_bytes(), 256).into_string()
}

fn required_failure_message(server: &McpServer) -> String {
    let safe_name = terminal_safe_name(&server.config.name);
    let failure = health_failure_for_state(
        ServerConfigFacts {
            required: true,
            ..server_config_facts(server)
        },
        connection_state(server.state),
        authentication_state(server),
        &server.config.name,
    )
    .unwrap_or_else(|| "Check the trusted profile configuration and retry.".to_owned());
    format!("Required MCP server '{safe_name}' failed to start: {failure}")
}

/// Applies admitted workspace configuration without replacing healthy equals.
///
/// Servers in `candidate` that are taken into the roster are removed from that
/// vec. When `retain_on_required_failure` is true and authority was not
/// reduced, a required server that fails to start returns an owned message and
/// leaves the previous roster in place.
///
/// # Errors
///
/// [`ReconcileError`] when the work is cancelled, the runtime is retiring, a
/// required server fails under retention, or a connection attempt fails.
///
/// This runtime is polled on one thread, so the guard cannot migrate onto another worker.
#[allow(clippy::await_holding_lock)]
pub async fn reconcile<'run, 'reader>(
    runtime: &mut McpRuntime,
    mut candidate: Option<ReconcileCandidate>,
    run: DiscoveryRun<'run, 'reader>,
    cancel: &AtomicBool,
    retain_on_required_failure: bool,
) -> Result<Option<String>, ReconcileError> {
    let _lock = runtime.reload_guard.lock();
    if cancel.load(Ordering::Acquire) || runtime.retiring().load(Ordering::Acquire) {
        return Err(ReconcileError::Cancelled);
    }

    let configured_names: Vec<String> = candidate
        .as_ref()
        .map(|next| {
            next.servers
                .iter()
                .filter(|server| {
                    server.config.source == ConfigSource::Workspace
                        && server.config.enabled
                        && server.config.workspace_admission == Some(WorkspaceAdmission::Approved)
                })
                .map(|server| server.config.name.clone())
                .collect()
        })
        .unwrap_or_default();

    let mut authority_reduced = false;
    for server in &mut runtime.servers {
        if !configured_workspace(&server.config) {
            continue;
        }
        if !configured_names.iter().any(|name| name == &server.config.name) {
            server.mark_retiring();
            authority_reduced = true;
        }
    }

    let mut current = std::mem::take(&mut runtime.servers);
    let mut desired = Vec::new();
    let mut work = Vec::new();
    let incoming = candidate
        .as_mut()
        .map(|next| std::mem::take(&mut next.servers))
        .unwrap_or_default();

    for mut next in incoming {
        if let Some(index) = current
            .iter()
            .position(|existing| server_reusable(existing, &next.config))
        {
            desired.push(current.remove(index));
            continue;
        }
        match decide(
            next.config.enabled,
            next.config.required,
            next.config.workspace_admission,
            Phase::All,
        ) {
            Decision::Connect => work.push(next),
            Decision::Disabled => {
                next.state = ServerState::Disabled;
                desired.push(next);
            }
            Decision::Deferred => desired.push(next),
        }
    }

    for server in &mut current {
        server.connecting = true;
    }

    connect_batch(
        &mut work,
        &current,
        run,
        cancel,
        runtime.retiring().as_ref(),
        runtime.elicitation(),
    )
    .await?;
    desired.extend(work);

    if cancel.load(Ordering::Acquire) || runtime.retiring().load(Ordering::Acquire) {
        runtime.servers = current;
        runtime.servers.extend(desired);
        return Err(ReconcileError::Cancelled);
    }

    if retain_on_required_failure
        && !authority_reduced
        && let Some(server) = desired
            .iter()
            .find(|server| server.config.required && server.state != ServerState::Ready)
    {
        let message = required_failure_message(server);
        runtime.servers = current;
        runtime.servers.extend(desired);
        return Err(ReconcileError::RequiredFailure(message));
    }

    for server in &mut current {
        server.connecting = false;
        if !desired.iter().any(|entry| entry.config.name == server.config.name) {
            server.mark_retiring();
        }
    }

    runtime.servers = desired;
    runtime.discovery = DiscoveryState::Complete;

    if let Some(mut next) = candidate {
        runtime.workspace_diagnostics = std::mem::take(&mut next.diagnostics);
    } else {
        runtime.workspace_diagnostics.clear();
    }

    for server in &mut current {
        server.connecting = false;
    }
    drain_retired_servers(&mut current, run.waiters, run.seams).await;
    Ok(None)
}

async fn connect_batch<'run, 'reader>(
    work: &mut [McpServer],
    retained: &[McpServer],
    run: DiscoveryRun<'run, 'reader>,
    cancel: &AtomicBool,
    retiring: &AtomicBool,
    elicitation: Capabilities,
) -> Result<Vec<Option<SubscriptionState<'reader>>>, ReconcileError> {
    if work.is_empty() {
        return Ok(Vec::new());
    }
    let mut claimed = HashSet::new();
    for server in retained {
        server.retract_tool_names(&mut claimed);
    }
    let work_count = work.len();
    let mut subscriptions = Vec::with_capacity(work_count);
    for server in work.iter_mut() {
        if cancel.load(Ordering::Acquire) {
            while subscriptions.len() < work_count {
                subscriptions.push(None);
            }
            return Ok(subscriptions);
        }
        server.connecting = true;
        match super::discovery_pass::connect_one_server(server, &mut claimed, run, cancel, retiring, elicitation).await
        {
            Ok(subscription) => subscriptions.push(subscription),
            Err(failure) => {
                server.connecting = false;
                if cancel.load(Ordering::Acquire) {
                    subscriptions.push(None);
                    while subscriptions.len() < work_count {
                        subscriptions.push(None);
                    }
                    return Ok(subscriptions);
                }
                if server.connection.last_error.is_none() {
                    server.fail(&failure.to_string());
                } else {
                    server.state = ServerState::Failed;
                }
                return Err(failure.into());
            }
        }
        server.connecting = false;
    }
    Ok(subscriptions)
}

/// Stops revoked workspace authority immediately without touching profile servers.
#[must_use]
pub fn revoke_workspace_except_names(runtime: &mut McpRuntime, names: &[&str]) -> bool {
    let mut reduced = false;
    for server in &mut runtime.servers {
        if !configured_workspace(&server.config) || server.retiring {
            continue;
        }
        let retained = names.iter().any(|name| **name == server.config.name);
        if !retained {
            server.mark_retiring();
            reduced = true;
        }
    }
    reduced
}

/// Removes every server previously marked for retirement.
pub async fn drain_retired_servers(servers: &mut Vec<McpServer>, waiters: &dyn LegacyUrlWaiters, seams: PostSeams<'_>) {
    let mut index = 0;
    while index < servers.len() {
        if servers[index].retiring {
            let mut server = servers.remove(index);
            server.stop_subscription();
            let detached = server.detach_published(waiters);
            detached.retire(Shutdown::Graceful, seams).await;
        } else {
            index += 1;
        }
    }
}

/// Names every enabled workspace server still waiting for trust approval.
#[must_use]
pub fn pending_workspace_names(servers: &[McpServer]) -> Vec<String> {
    servers
        .iter()
        .filter(|server| {
            server.config.enabled
                && server.config.source == ConfigSource::Workspace
                && server.config.workspace_admission == Some(WorkspaceAdmission::Pending)
        })
        .map(|server| terminal_safe_name(&server.config.name))
        .collect()
}

/// The first enabled workspace server still waiting for trust approval.
#[must_use]
pub fn first_pending_workspace_name(servers: &[McpServer]) -> Option<String> {
    servers.iter().find_map(|server| {
        (server.config.enabled
            && server.config.source == ConfigSource::Workspace
            && server.config.workspace_admission == Some(WorkspaceAdmission::Pending))
        .then(|| server.config.name.clone())
    })
}

/// Whether any enabled workspace server is still waiting for trust approval.
#[must_use]
pub fn has_pending_workspace(servers: &[McpServer]) -> bool {
    first_pending_workspace_name(servers).is_some()
}

/// Appends parse diagnostics from a workspace load into the runtime record.
pub fn take_workspace_diagnostics(runtime: &mut McpRuntime, diagnostics: &mut Vec<WorkspaceDiagnostic>) {
    runtime.workspace_diagnostics.append(diagnostics);
    diagnostics.clear();
}

impl McpRuntime {
    /// Applies admitted workspace configuration without replacing healthy equals.
    pub async fn reconcile<'run, 'reader>(
        &mut self,
        candidate: Option<ReconcileCandidate>,
        run: DiscoveryRun<'run, 'reader>,
        cancel: &AtomicBool,
        retain_on_required_failure: bool,
    ) -> Result<Option<String>, ReconcileError> {
        reconcile(self, candidate, run, cancel, retain_on_required_failure).await
    }

    /// Stops revoked workspace authority immediately without touching profile servers.
    #[must_use]
    pub fn revoke_workspace_except_names(&mut self, names: &[&str]) -> bool {
        revoke_workspace_except_names(self, names)
    }

    /// Removes every server previously marked for retirement.
    pub async fn drain_retired_servers(&mut self, waiters: &dyn LegacyUrlWaiters, seams: PostSeams<'_>) {
        drain_retired_servers(&mut self.servers, waiters, seams).await;
    }

    /// Whether the next configuration would reduce workspace authority.
    #[must_use]
    pub fn workspace_authority_reduced_against_configs(&self, next: &[McpServerConfig], phase: Phase) -> bool {
        self.servers
            .iter()
            .any(|current| !crate::project_config::config_retains_workspace_authority(&current.config, next, phase))
    }

    /// Names every enabled workspace server still waiting for trust approval.
    #[must_use]
    pub fn pending_workspace_names(&self) -> Vec<String> {
        pending_workspace_names(&self.servers)
    }

    /// The first enabled workspace server still waiting for trust approval.
    #[must_use]
    pub fn first_pending_workspace_name(&self) -> Option<String> {
        first_pending_workspace_name(&self.servers)
    }

    /// Whether any enabled workspace server is still waiting for trust approval.
    #[must_use]
    pub fn has_pending_workspace(&self) -> bool {
        has_pending_workspace(&self.servers)
    }

    /// Appends parse diagnostics from a workspace load into the runtime record.
    pub fn take_workspace_diagnostics(&mut self, diagnostics: &mut Vec<WorkspaceDiagnostic>) {
        take_workspace_diagnostics(self, diagnostics);
    }
}

#[cfg(test)]
mod tests;
