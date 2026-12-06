//! `TROGONAI_AGENT_LSP_COMPONENT`: where the language-server component is.
//!
//! Language-server diagnostics need two things: this naming the component built
//! by `mise run harness:component-lsp`, and `language_servers` in the person's settings
//! naming at least one server. Either alone does nothing. The variable is read
//! once, beside the entry's other selections, so a path that does not load
//! fails the launch with a message instead of quietly leaving diagnostics out;
//! the component is compiled once per process and every session shares it.
//!
//! The servers are the person's own and the workspace's they approved (see
//! `trogonai-agent lsp`); a workspace server waiting for approval is named once
//! when the session opens, so it never just silently does nothing.

mod constants;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use constants::{SELECTED, SESSION, VARIABLE};
use std::fmt::Write as _;
use trogonai_harness_config::{LanguageServerTimings, LanguageServers};
use trogonai_harness_config::{PendingReason, WorkspaceServerTrust as Trust};
use trogonai_harness_host::LanguageServices;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host_native::language_services::LspComponent;
use trogonai_harness_lsp::LspConfig;

/// Loads the component `environment` selects, if it selects one.
///
/// # Errors
///
/// Returns the message to print when the variable is set but its component
/// cannot be loaded.
pub(crate) fn select(environment: &dyn Environment) -> Result<(), String> {
    let Some(path) = environment.var(VARIABLE).filter(|path| !path.trim().is_empty()) else {
        let _ = SELECTED.set(None);
        return Ok(());
    };
    let component = LspComponent::from_file(Path::new(path.trim())).map_err(|error| format!("{VARIABLE}: {error}"))?;
    let _ = SELECTED.set(Some(component));
    Ok(())
}

/// Language services this process opened, and how long a step waits for them.
#[derive(Clone)]
pub struct LanguageHandle {
    /// The servers.
    pub(crate) services: Arc<dyn LanguageServices>,
    /// How long a step waits for diagnostics.
    pub(crate) deadline: Duration,
}

/// The process's language session, opening it on first use.
///
/// Nothing opens under the isolated execution backend, whose commands run in a
/// container a language server started here could not see. A half-configured
/// setup is reported once through `notice`.
pub(crate) fn session(
    servers: Option<&LanguageServers>,
    timings: LanguageServerTimings,
    roots: &[PathBuf],
    environment: &dyn Environment,
    notice: impl Fn(&str),
) -> Option<LanguageHandle> {
    SESSION
        .get_or_init(|| {
            if crate::execution_backend::is_docker(environment) {
                return None;
            }
            announce_pending(servers.map_or(&[][..], |servers| servers.pending.as_slice()), &notice);
            match open(servers, timings, roots) {
                Ok(handle) => Some(handle),
                Err(missing) => {
                    if let Some(text) = missing.notice() {
                        notice(text);
                    }
                    None
                }
            }
        })
        .clone()
}

/// Tells the person about each workspace server that waits for their approval.
pub(crate) fn announce_pending(pending: &[trogonai_harness_config::PendingLanguageServer], notice: impl Fn(&str)) {
    for server in pending {
        notice(&server.notice());
    }
}

/// Opens language services for one session, without the process-wide cache.
///
/// What an ACP server needs: each of its sessions may name another workspace,
/// so each gets servers of its own, opened and shut down with the session.
pub(crate) fn open_uncached(
    servers: Option<&LanguageServers>,
    timings: LanguageServerTimings,
    roots: &[PathBuf],
    environment: &dyn Environment,
) -> Result<LanguageHandle, Missing> {
    if crate::execution_backend::is_docker(environment) {
        return Err(Missing::NotRequested);
    }
    open(servers, timings, roots)
}

/// Stops the process's language servers, if any were opened.
pub fn shutdown_session() {
    if let Some(Some(handle)) = SESSION.get() {
        futures_executor::block_on(handle.services.shutdown());
    }
}

/// Why a session has no language services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// Servers are configured but no component was selected.
    NoComponent,
    /// A component was selected but no server is configured.
    NoServers,
    /// Neither was asked for.
    NotRequested,
}

impl Missing {
    /// The one line a person is told, when there is anything to tell.
    pub(crate) const fn notice(self) -> Option<&'static str> {
        match self {
            Self::NoComponent => Some(
                "language_servers is configured, but TROGONAI_AGENT_LSP_COMPONENT does not name the language-server component; diagnostics are off",
            ),
            Self::NoServers => Some(
                "TROGONAI_AGENT_LSP_COMPONENT is set, but language_servers configures no server; diagnostics are off",
            ),
            Self::NotRequested => None,
        }
    }
}

/// Opens language services under `roots` for the configured `servers`, with the
/// component [`select`] loaded.
pub fn open(
    servers: Option<&LanguageServers>,
    timings: LanguageServerTimings,
    roots: &[PathBuf],
) -> Result<LanguageHandle, Missing> {
    let component = SELECTED.get().cloned().flatten();
    let config = config_for(servers, timings, roots);
    match (component, config) {
        (Some(component), Some(config)) => Ok(LanguageHandle {
            services: component.open(config),
            deadline: Duration::from_millis(u64::from(timings.deadline_ms)),
        }),
        (None, Some(_)) => Err(Missing::NoComponent),
        (Some(_), None) => Err(Missing::NoServers),
        (None, None) => Err(Missing::NotRequested),
    }
}

/// The client's configuration from the person's settings, or `None` when no
/// server is configured.
pub(crate) fn config_for(
    servers: Option<&LanguageServers>,
    timings: LanguageServerTimings,
    roots: &[PathBuf],
) -> Option<LspConfig> {
    servers?.lsp_config(timings, roots)
}

/// What `trogonai-agent lsp list` prints: the person's own servers, then each
/// server the workspace configures with what is decided about it.
pub(crate) fn render_trust(settings: &trogonai_harness_config::Settings) -> String {
    let mut out = String::new();
    let own = settings
        .language_servers
        .as_ref()
        .map_or(&[][..], |servers| servers.servers.as_slice());
    let workspace = settings
        .workspace_language_servers
        .as_ref()
        .map_or(&[][..], |servers| servers.servers.as_slice());
    if own.is_empty() && workspace.is_empty() {
        return "No language servers are configured.\n".to_owned();
    }
    for server in own {
        let _ = writeln!(out, "{}  {}  (your settings)", server.name, server.command_line());
    }
    let none = trogonai_harness_config::LanguageServerApprovals::default();
    let approvals = settings.language_server_approvals.as_ref().unwrap_or(&none);
    for server in workspace {
        let status = match approvals.decide(own, server) {
            Trust::Shadowed => "workspace; yours runs instead",
            Trust::Declined => "workspace; declined",
            Trust::Approved => "workspace; approved",
            Trust::Pending(PendingReason::Changed) => "workspace; changed since approved, waiting for approval",
            Trust::Pending(PendingReason::NotApproved) => "workspace; waiting for approval",
        };
        let _ = writeln!(out, "{}  {}  ({status})", server.name, server.command_line());
    }
    out
}

#[cfg(test)]
mod tests;
