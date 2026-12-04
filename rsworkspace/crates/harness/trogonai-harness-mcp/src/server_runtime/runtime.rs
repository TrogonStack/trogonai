//! The object that owns every configured server, and the leases held on it.
//!
//! A runtime is what a surface holds while it is talking to MCP servers. It
//! owns the servers, the record of legacy URL interactions still open, and the
//! elicitation capabilities every legacy connection is opened with. It also
//! owns its own retirement: a runtime that is going away stops taking new work,
//! tells everybody waiting on it that no answer is coming, and is only finished
//! once the work already in flight has handed its leases back.
//!
//! The generation is the part that matters outside this module. Every runtime
//! is given a number that is never reused, and an authority captured against
//! one runtime carries that number, so an authority that outlives the runtime
//! it was granted by fails its check rather than being honoured against the
//! next one.

use crate::credential_store::CredentialPublication;

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;

use crate::call_result::LegacyUrlCompletionSink;
use crate::elicitation::Capabilities;
use crate::project_config::WorkspaceDiagnostic;
use crate::runtime::InputResponder;
use crate::server_runtime::catalog::DiscoveryState;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::legacy_url_registry::{LegacyUrlRegistry, Waiters};
use crate::server_runtime::limits::{allocate_legacy_url_runtime_generation, allocate_runtime_generation};
use crate::server_runtime::reload_guard::ReloadGuard;
use crate::server_runtime::roster::{AddServerError, add_server};
use crate::server_runtime::server::{LegacyUrlWaiters, McpServer, Shutdown};
use crate::streamable_http::PostSeams;

mod constants;
use constants::TRACE_SCOPE;

/// Why a server could not join the runtime roster.
#[derive(Debug, thiserror::Error)]
pub enum AddRuntimeServerError {
    /// Discovery has already started.
    #[error("the MCP runtime has already started discovery")]
    AlreadyStarted,
    /// The configuration is inconsistent.
    #[error(transparent)]
    Config(#[from] AddServerError),
}

/// The right to use a runtime, held for as long as one piece of work runs.
///
/// A runtime that has been told to retire hands out no more of these, and is
/// not finished retiring until every one already handed out has been dropped.
#[derive(Debug)]
pub struct RuntimeLease<'tracer> {
    held: Arc<AtomicUsize>,
    tracer: &'tracer Tracer,
}

impl Drop for RuntimeLease<'_> {
    fn drop(&mut self) {
        let held = self.held.fetch_sub(1, Ordering::AcqRel).saturating_sub(1);
        trace_log!(self.tracer, TRACE_SCOPE, "runtime lease released active_users={}", held);
    }
}

/// A retirement that has been signalled, and may not have finished.
///
/// This is the same wait, turned inside out: the caller holds it and asks.
#[derive(Clone, Debug)]
pub struct Retirement {
    held: Arc<AtomicUsize>,
}

impl Retirement {
    /// How many leases are still out.
    #[must_use]
    pub fn outstanding(&self) -> usize {
        self.held.load(Ordering::Acquire)
    }

    /// Whether every lease has been handed back.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.outstanding() == 0
    }
}

/// Transport work left after applying an authoritative configuration roster.
#[derive(Debug)]
pub struct RosterUpdate {
    /// Withdrawn authorities whose old transports must close.
    pub retired: Vec<McpServer>,
    /// New authorities whose transports have not started.
    pub starting: Vec<McpServer>,
}

/// Shared identity for independently owned server operations.
#[derive(Clone, Debug)]
pub struct RuntimeIdentity {
    generation: NonZeroU64,
    elicitation: Capabilities,
    held: Arc<AtomicUsize>,
}

impl RuntimeIdentity {
    /// Keeps a transport bound to this identity without a surface-local sink.
    #[must_use]
    pub fn with_transport(&self, server: McpServer) -> McpTransportRuntime {
        let publication = server.authority.credential_publication();
        McpTransportRuntime {
            generation: self.generation,
            legacy_url_generation: server.authority.legacy_url_generation(),
            retiring: server.authority.retiring(),
            credential_publication: publication,
            servers: vec![server],
            legacy_urls: LegacyUrlRegistry::new(),
            elicitation: self.elicitation,
            discovery: DiscoveryState::Idle,
            deferred_discovery: DiscoveryState::Idle,
            discovery_cancelled: Arc::new(AtomicBool::new(false)),
            held: Arc::clone(&self.held),
            workspace_diagnostics: Vec::new(),
            reload_guard: ReloadGuard::default(),
        }
    }
}

/// A surface-local MCP runtime and its legacy URL completion sink.
///
/// Transport state can be shared independently; a completion sink stays on
/// the surface that owns its notification channel.
pub struct McpRuntime {
    transport: McpTransportRuntime,
    sink: Option<Box<dyn LegacyUrlCompletionSink>>,
}

impl std::fmt::Debug for McpRuntime {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.transport.fmt(out)
    }
}

impl std::ops::Deref for McpRuntime {
    type Target = McpTransportRuntime;

    fn deref(&self) -> &Self::Target {
        &self.transport
    }
}

impl std::ops::DerefMut for McpRuntime {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.transport
    }
}

impl McpRuntime {
    /// Creates an empty surface-local runtime.
    #[must_use]
    pub fn new(elicitation: Capabilities) -> Self {
        Self::from_transport(McpTransportRuntime::new(elicitation))
    }

    /// Consumes the local wrapper, dropping its local sink and retaining transport authority.
    #[must_use]
    pub fn into_transport(self) -> McpTransportRuntime {
        self.transport
    }

    fn from_transport(transport: McpTransportRuntime) -> Self {
        Self { transport, sink: None }
    }

    /// Leases one server without transferring this surface's completion sink.
    #[must_use]
    pub fn lease_server(&mut self, index: usize) -> Option<Self> {
        self.transport.lease_server(index).map(Self::from_transport)
    }

    /// Where legacy URL interactions are tracked, if anywhere.
    #[must_use]
    pub fn sink(&self) -> Option<&dyn LegacyUrlCompletionSink> {
        self.sink.as_deref()
    }

    /// Says where legacy URL interactions are to be tracked.
    ///
    /// The first sink to be set is what gives the legacy URL side of this
    /// runtime its own generation, because until something is listening there
    /// is nothing for a completion to be matched against.
    pub fn set_legacy_url_completion_sink(&mut self, sink: Option<Box<dyn LegacyUrlCompletionSink>>) {
        if sink.is_some() {
            self.legacy_url_generation
                .get_or_init(allocate_legacy_url_runtime_generation);
        }
        self.sink = sink;
    }
}

/// MCP transport and authority state, independent of surface-local callbacks.
pub struct McpTransportRuntime {
    generation: NonZeroU64,
    legacy_url_generation: Arc<std::sync::OnceLock<NonZeroU64>>,
    /// Every server this runtime was configured with.
    pub servers: Vec<McpServer>,
    /// What is still held about legacy URL interactions.
    pub legacy_urls: LegacyUrlRegistry,
    elicitation: Capabilities,
    /// How far the discovery pass over every server has got.
    pub discovery: DiscoveryState,
    /// How far the deferred discovery pass has got.
    pub deferred_discovery: DiscoveryState,
    discovery_cancelled: Arc<AtomicBool>,
    retiring: Arc<AtomicBool>,
    credential_publication: CredentialPublication,
    held: Arc<AtomicUsize>,
    /// Parse problems from the workspace configuration last applied.
    pub workspace_diagnostics: Vec<WorkspaceDiagnostic>,
    /// Serializes reload and reconciliation work.
    pub reload_guard: ReloadGuard,
}

impl std::fmt::Debug for McpTransportRuntime {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("McpRuntime")
            .field("generation", &self.generation)
            .field("legacy_url_generation", &self.legacy_url_generation)
            .field("servers", &self.servers.len())
            .field("discovery", &self.discovery)
            .finish_non_exhaustive()
    }
}

impl McpTransportRuntime {
    /// A runtime holding no servers, opening legacy connections with these
    /// capabilities.
    ///
    /// Here that is [`Capabilities::default`], handed in by the caller.
    #[must_use]
    pub fn new(elicitation: Capabilities) -> Self {
        let credential_publication = CredentialPublication::default();
        Self {
            generation: allocate_runtime_generation(),
            legacy_url_generation: Arc::default(),
            servers: Vec::new(),
            legacy_urls: LegacyUrlRegistry::new(),
            elicitation,
            discovery: DiscoveryState::Idle,
            deferred_discovery: DiscoveryState::Idle,
            discovery_cancelled: Arc::new(AtomicBool::new(false)),
            retiring: credential_publication.retirement_flag(),
            credential_publication,
            held: Arc::new(AtomicUsize::new(0)),
            workspace_diagnostics: Vec::new(),
            reload_guard: ReloadGuard::default(),
        }
    }

    /// Adds a configured server before discovery has started.
    ///
    /// # Errors
    ///
    /// [`AddServerError`] when the configuration is inconsistent, or
    /// [`AddRuntimeServerError::AlreadyStarted`] when discovery has already begun.
    pub fn add_server(&mut self, config: McpServerConfig) -> Result<(), AddRuntimeServerError> {
        if self.discovery != DiscoveryState::Idle {
            return Err(AddRuntimeServerError::AlreadyStarted);
        }
        add_server(&mut self.servers, config).map_err(AddRuntimeServerError::Config)?;
        Ok(())
    }

    /// Preserves unchanged authorities and withdraws changed ones before startup.
    #[must_use]
    pub fn reconcile_configuration(
        &mut self,
        configurations: Vec<McpServerConfig>,
        diagnostics: Vec<WorkspaceDiagnostic>,
        elicitation: Capabilities,
    ) -> Option<RosterUpdate> {
        if self.retiring.load(Ordering::Acquire) {
            return None;
        }
        let capabilities_changed = self.elicitation != elicitation;
        self.elicitation = elicitation;
        let mut previous = std::mem::take(&mut self.servers);
        let mut starting = Vec::new();
        for config in configurations {
            if let Some(index) = previous.iter().position(|server| {
                !capabilities_changed
                    && !server.retiring
                    && !server.authority.retiring().load(Ordering::Acquire)
                    && crate::project_config::same_server_config(&server.config, &config)
            }) {
                self.servers.push(previous.remove(index));
            } else {
                let mut server = McpServer::configured(config.clone());
                if crate::startup_admission::decide(
                    config.enabled,
                    config.required,
                    config.workspace_admission,
                    crate::startup_admission::Phase::All,
                ) != crate::startup_admission::Decision::Connect
                {
                    server.state = crate::server_runtime::catalog::ServerState::Disabled;
                    self.servers.push(server);
                    continue;
                }
                let mut placeholder = McpServer::configured(config);
                placeholder.authority = server.authority.clone();
                placeholder.connecting = true;
                self.servers.push(placeholder);
                starting.push(server);
            }
        }
        for server in &mut previous {
            server.mark_retiring();
        }
        self.workspace_diagnostics = diagnostics;
        self.discovery = DiscoveryState::Complete;
        self.deferred_discovery = DiscoveryState::Complete;
        Some(RosterUpdate {
            retired: previous,
            starting,
        })
    }

    /// Identity retained by server operations while the roster changes.
    #[must_use]
    pub fn identity(&self) -> RuntimeIdentity {
        RuntimeIdentity {
            generation: self.generation,
            elicitation: self.elicitation,
            held: Arc::clone(&self.held),
        }
    }

    /// Borrows one transport without withdrawing the other published servers.
    #[must_use]
    pub fn lease_server(&mut self, index: usize) -> Option<Self> {
        let server = self.servers.get(index)?;
        if self.retiring.load(Ordering::Acquire) || server.retiring || server.connecting || server.leased {
            return None;
        }
        let placeholder = server.lease_placeholder();
        let server = std::mem::replace(&mut self.servers[index], placeholder);
        let mut borrowed = self.identity().with_transport(server);
        borrowed.discovery = self.discovery;
        borrowed.deferred_discovery = self.deferred_discovery;
        borrowed.workspace_diagnostics = self.workspace_diagnostics.clone();
        Some(borrowed)
    }

    /// The number this runtime was given, which is never reused.
    #[must_use]
    pub const fn generation(&self) -> NonZeroU64 {
        self.generation
    }

    /// The number the legacy URL side of this runtime was given, once
    /// something has asked to be told about completions.
    #[must_use]
    pub fn legacy_url_generation(&self) -> Option<NonZeroU64> {
        self.legacy_url_generation.get().copied()
    }

    /// The capabilities every legacy connection is opened with.
    #[must_use]
    pub const fn elicitation(&self) -> Capabilities {
        self.elicitation
    }

    /// The flag every connection watches to learn the runtime is going away.
    #[must_use]
    pub fn retiring(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.retiring)
    }

    /// The authority durable credential saves must share with retirement.
    #[must_use]
    pub fn credential_publication(&self) -> CredentialPublication {
        self.credential_publication.clone()
    }

    /// Revokes publication and signals retirement after admitted writes settle.
    pub fn signal_retirement(&self) {
        self.credential_publication.retire();
        for server in &self.servers {
            server.authority.retire();
        }
    }

    /// The flag a discovery pass watches to learn it has been called off.
    #[must_use]
    pub fn discovery_cancelled(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.discovery_cancelled)
    }

    /// Binds a person who completes URL interactions through this runtime's UI.
    ///
    /// A missing, noninteractive, or retired owner grants no URL epoch. Server
    /// notification completion continues to use the separately installed sink.
    #[must_use]
    pub fn bind_manual_url_owner(&mut self, owner: Option<&dyn InputResponder>) -> Option<NonZeroU64> {
        let owner = owner?;
        if self.retiring.load(Ordering::Acquire)
            || !self.elicitation.url
            || !owner.capabilities().url
            || !owner.legacy_url_manual_completion()
        {
            return None;
        }
        Some(
            *self
                .legacy_url_generation
                .get_or_init(allocate_legacy_url_runtime_generation),
        )
    }

    /// Takes a lease on the runtime, unless it is retiring.
    ///
    /// A caller that gets nothing back must not go on to use the runtime: it
    /// is on its way out and the work would not be waited for.
    #[must_use]
    pub fn acquire_use<'tracer>(&self, tracer: &'tracer Tracer) -> Option<RuntimeLease<'tracer>> {
        if self.retiring.load(Ordering::Acquire) {
            return None;
        }
        let held = self.held.fetch_add(1, Ordering::AcqRel) + 1;
        trace_log!(tracer, TRACE_SCOPE, "runtime lease acquired active_users={}", held);
        Some(RuntimeLease {
            held: Arc::clone(&self.held),
            tracer,
        })
    }

    /// Stops the runtime taking new work and tells everything in flight to give
    /// up.
    ///
    /// What is returned reports whether the leases already out have come back.
    /// The runtime may only be dropped once they have.
    pub fn retire(&mut self, waiters: &Waiters<'_>, tracer: &Tracer) -> Retirement {
        self.signal_retirement();
        self.discovery_cancelled.store(true, Ordering::Release);
        self.deferred_discovery = DiscoveryState::Complete;
        self.cancel_all_legacy_url_waiters(waiters, tracer);
        for server in &mut self.servers {
            server.stop_subscription();
        }
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "runtime retirement signalled active_users={}",
            self.held.load(Ordering::Acquire)
        );
        Retirement {
            held: Arc::clone(&self.held),
        }
    }

    /// Tells everybody waiting on one connection that no answer is coming, and
    /// throws away what was being held for it.
    pub fn cancel_legacy_url_waiters_for_server(
        &mut self,
        waiters: &Waiters<'_>,
        server_name: &str,
        connection_generation: u64,
        tracer: &Tracer,
    ) {
        waiters.cancel_for_server(server_name, connection_generation);
        self.legacy_urls
            .drop_for_source(server_name, connection_generation, tracer);
    }

    /// Tells everybody waiting on anything that no answer is coming, and throws
    /// away everything that was being held.
    pub fn cancel_all_legacy_url_waiters(&mut self, waiters: &Waiters<'_>, tracer: &Tracer) {
        waiters.cancel_everybody();
        self.legacy_urls.drop_everything(tracer);
    }

    /// Takes every connection down, letting each server finish, and gives up
    /// the servers.
    ///
    /// Rust drops what it owns, so all that is left is the part a drop cannot do: telling each
    /// server to stop and waiting for its transport to close.
    pub async fn close(&mut self, waiters: &dyn LegacyUrlWaiters, seams: PostSeams<'_>) {
        self.discovery_cancelled.store(true, Ordering::Release);
        self.deferred_discovery = DiscoveryState::Complete;
        for server in &mut self.servers {
            server.stop_subscription();
            let detached = server.detach_published(waiters);
            detached.retire(Shutdown::Immediate, seams).await;
        }
        self.servers.clear();
    }
}

#[cfg(test)]
mod tests;
