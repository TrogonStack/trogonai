//! Connecting every configured server, once.
//!
//! Discovery is the pass that turns a list of configured servers into a set of
//! open connections and a catalog of tools. It runs at most once at a time: a
//! runtime already part-way through a pass is left to finish it rather than
//! started again, which is what keeps two callers reaching for MCP at the same
//! moment from starting every child twice.
//!
//! Which servers a pass touches is the [`Phase`] it runs in. Every surface but
//! one connects everything at once. The Ask surface splits the work: the
//! servers a turn cannot proceed without connect before the first prompt, and
//! the rest connect afterwards, so startup is not held up by a server nothing
//! is about to ask anything of.
//!
//! Names are claimed across the whole pass, not per server, because two servers
//! may publish a tool by the same name and only one of them can have it. The
//! servers a phase is deferring are seeded into the claim first: they already
//! hold their names from an earlier pass, and a server connecting now must not
//! take a name out from under one that is only waiting its turn.
//!
//! A child process is the one transport that is retried. Starting a child is
//! cheap and children fail for reasons that pass, so a stdio server is given
//! its configured number of restarts before the failure is the server's.
//!
//! Change subscriptions belong to whoever drives them, so the ones a pass opens
//! are handed back to the caller rather than stored on the runtime.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Environment, ProcessAttach, trace_log};

use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::contract::McpTransport;
use crate::elicitation::Capabilities;
use crate::features::tools;
use crate::operation_control::OperationHaltedError;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::catalog::{DiscoveryState, ServerState};
use crate::server_runtime::connect::{ConnectError, ProtocolDiagnostic, ServerConnect, connect_server};
use crate::server_runtime::connection::{ConnectionControl, ConnectionTimeout, startup_deadline_ms};
use crate::server_runtime::credential_lifecycle::{
    CredentialError, CredentialLifecycle, StoredCredentialsSlot, load_stored_credentials_from,
};
use crate::server_runtime::published_tools::{ReservedToolNames, ToolPublication};
use crate::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use crate::server_runtime::server::{LegacyUrlWaiters, McpServer};
use crate::server_runtime::server_recovery::wait_out_restart_backoff;
use crate::startup_admission::{Decision, Phase, decide};
use crate::stdio::RequestError;
use crate::streamable_http::PostSeams;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

mod constants;
use constants::TRACE_SCOPE;

/// Everything a discovery pass needs that is not the runtime itself.
///
/// One of these stands for the whole pass. What it carries is what every
/// server in the pass is connected with; the parts that name one server, its
/// published tools and the authority reaching it, are built per server from it.
#[derive(Clone, Copy)]
pub struct DiscoveryRun<'run, 'reader> {
    /// Starts a child process, for the servers that are one.
    pub attach: &'run dyn ProcessAttach,
    /// Carries messages and watches the clock while they are in flight.
    pub seams: PostSeams<'run>,
    /// What renews the credentials a remote server is reached under.
    pub lifecycle: &'run CredentialLifecycle<'run>,
    /// The authority the pass is running under.
    pub access: Access<'run>,
    /// The runtime generation that authority was granted by.
    pub runtime_generation: u64,
    /// Who is told when credentials being waited on are given up.
    pub waiters: &'run dyn LegacyUrlWaiters,
    /// Where the configured headers read their values from.
    pub environment: &'run dyn Environment,
    /// The version the runtime names itself by in every handshake.
    pub app_version: &'run str,
    /// What a catalog may be made of.
    pub limits: &'run tools::Limits,
    /// The names something other than a server already answers to.
    pub reserved: &'run dyn ReservedToolNames,
    /// Renders a modern refusal into what a server is left holding.
    pub diagnostic: &'run dyn ProtocolDiagnostic,
    /// Reports whether a subscription's reader has finished.
    pub reader: &'reader dyn ReaderStatus,
    /// Where the pass says what it did.
    pub tracer: &'run Tracer,
}

impl std::fmt::Debug for DiscoveryRun<'_, '_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DiscoveryRun")
            .field("runtime_generation", &self.runtime_generation)
            .field("app_version", &self.app_version)
            .finish_non_exhaustive()
    }
}

/// Why one server could not be connected to during a pass.
#[derive(Debug, thiserror::Error)]
pub enum DiscoveryFailureError {
    /// The connection did not open in the time it was given.
    #[error("the connection to the MCP server ran out of time")]
    ConnectionTimedOut,
    /// The credentials this server would be reached under could not be read.
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// The connection itself would not open.
    #[error(transparent)]
    Connect(Box<ConnectError>),
}

/// The name this error type had before error types carried the `Error` suffix.
pub type DiscoveryFailure = DiscoveryFailureError;

impl From<ConnectError> for DiscoveryFailureError {
    fn from(error: ConnectError) -> Self {
        match error {
            ConnectError::TimedOut | ConnectError::Request(RequestError::TimedOut) => Self::ConnectionTimedOut,
            other => Self::Connect(Box::new(other)),
        }
    }
}

/// Why the deferred half of the Ask surface's startup did not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DeferredHaltedError {
    /// The runtime is going away and is taking no more work.
    #[error("the MCP runtime is retiring")]
    RuntimeRetired,
}

/// The name this error type had before error types carried the `Error` suffix.
pub type DeferredHalted = DeferredHaltedError;

/// What one call asking for the deferred servers found.
#[derive(Debug)]
pub enum DeferredPass<'reader> {
    /// They have already been connected.
    AlreadyDone,
    /// Somebody else is connecting them, so whoever asked has to wait.
    UnderWay,
    /// This call connected them, and these are the subscriptions it opened.
    ///
    /// Each slot is aligned with [`McpRuntime::servers`] by index. A server
    /// that was skipped, failed, or connected without a listener is `None`.
    Ran(Vec<Option<SubscriptionState<'reader>>>),
}

/// Why waiting on a discovery pass stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DiscoveryHaltedError {
    /// Whoever was waiting gave up.
    #[error("waiting for MCP discovery was cancelled")]
    Cancelled,
    /// The runtime went away while it was being waited on.
    #[error("the MCP runtime is no longer available")]
    RuntimeUnavailable,
}

/// The name this error type had before error types carried the `Error` suffix.
pub type DiscoveryHalted = DiscoveryHaltedError;

/// How far a discovery pass has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiscoveryWait {
    /// There is nothing left to wait for.
    Finished,
    /// It is still running.
    StillRunning,
}

/// What one server publishes its tools as during a pass.
fn publication<'names>(
    server_name: &'names str,
    run: DiscoveryRun<'names, '_>,
    transport: McpTransport,
) -> ToolPublication<'names> {
    ToolPublication {
        server_name,
        server_instructions: None,
        transport,
        protocol: StdioProtocol::Unselected,
        reserved: run.reserved,
        tracer: run.tracer,
    }
}

/// Connects one server, restarting a child that failed to start up.
///
/// Everything the failed attempt published is given back before the next one
/// is made, so a restart starts from the same place the first attempt did.
///
/// # Errors
///
/// [`ConnectError`] once the server has been restarted as many times as it is
/// configured to be.
async fn connect_server_bounded<'run, 'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    run: DiscoveryRun<'run, 'reader>,
    control: ConnectionControl<'_>,
    elicitation: Capabilities,
) -> Result<Option<SubscriptionState<'reader>>, ConnectError> {
    // Whichever attempt in this ladder explains itself first is the one kept:
    // `connect_server` clears `last_error` as it starts, so a later, less
    // specific exit would otherwise paper over the first attempt's reason.
    let mut first_explanation = None;
    loop {
        let server_name = server.config.name.clone();
        let published = publication(&server_name, run, server.config.transport);
        let outcome = connect_server(
            server,
            claimed,
            ServerConnect {
                publication: &published,
                attach: run.attach,
                seams: run.seams,
                control,
                lifecycle: run.lifecycle,
                access: AuthEffectAccess {
                    access: run.access,
                    runtime_generation: run.runtime_generation,
                    target: Target::ToolServer(&server_name),
                },
                waiters: run.waiters,
                environment: run.environment,
                app_version: run.app_version,
                limits: run.limits,
                elicitation,
                diagnostic: run.diagnostic,
            },
            run.reader,
        )
        .await;
        let error = match outcome {
            Ok(subscription) => return Ok(subscription),
            Err(error) => error,
        };
        if first_explanation.is_none() {
            first_explanation = server.connection.last_error.clone();
        } else {
            server.connection.last_error = first_explanation.clone();
        }
        server.retract_tool_names(claimed);
        server.clear_tools();
        server.disconnect(run.seams).await;
        // A restart that ran out of the same budget the first attempt did is
        // not given another attempt at it: the deadline belongs to the whole
        // connection operation, and a budget already spent stays spent.
        if matches!(error, ConnectError::TimedOut) || server.restart_attempts >= server.config.restart_limit {
            return Err(error);
        }
        server.restart_attempts += 1;
        wait_out_restart_backoff(server.restart_attempts, &control, run.seams).await?;
        trace_log!(
            run.tracer,
            TRACE_SCOPE,
            "restarting stdio server after startup failure server={} attempt={} err={}",
            server_name,
            server.restart_attempts,
            error
        );
    }
}

/// Connects one server the way a discovery pass connects it.
///
/// The credentials kept for the server are read first, because a connection
/// opened without them would only be told to authenticate. A store that cannot
/// be read securely leaves the server failed rather than unauthenticated: it is
/// not that the server refused, it is that runtime cannot tell what it holds.
///
/// # Errors
///
/// [`DiscoveryFailureError`] when the credentials could not be read or the
/// connection would not open.
async fn connect_server_for_discovery<'run, 'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    run: DiscoveryRun<'run, 'reader>,
    control: ConnectionControl<'_>,
    elicitation: Capabilities,
    stored: &mut StoredCredentialsSlot,
) -> Result<Option<SubscriptionState<'reader>>, DiscoveryFailureError> {
    if let Err(error) = load_stored_credentials_from(server, &control, run.seams.clock, run.lifecycle, stored).await {
        if matches!(error, CredentialError::Halted(OperationHaltedError::Cancelled(_))) {
            return Err(error.into());
        }
        trace_log!(
            run.tracer,
            TRACE_SCOPE,
            "credential load failed server={} err={}",
            server.config.name,
            error
        );
        server.fail("Stored MCP credentials could not be read securely.");
        return Err(error.into());
    }
    if server.config.transport == McpTransport::Stdio {
        return Ok(connect_server_bounded(server, claimed, run, control, elicitation).await?);
    }
    let server_name = server.config.name.clone();
    let published = publication(&server_name, run, server.config.transport);
    Ok(connect_server(
        server,
        claimed,
        ServerConnect {
            publication: &published,
            attach: run.attach,
            seams: run.seams,
            control,
            lifecycle: run.lifecycle,
            access: AuthEffectAccess {
                access: run.access,
                runtime_generation: run.runtime_generation,
                target: Target::ToolServer(&server_name),
            },
            waiters: run.waiters,
            environment: run.environment,
            app_version: run.app_version,
            limits: run.limits,
            elicitation,
            diagnostic: run.diagnostic,
        },
        run.reader,
    )
    .await?)
}

/// Everything that can stop one server's turn in a pass.
struct AttemptBounds<'bounds> {
    cancel: &'bounds AtomicBool,
    retiring: &'bounds AtomicBool,
    server_timeout_ms: Option<u32>,
}

/// Connects one server during reconciliation or deferred Ask activation.
pub(crate) async fn connect_one_server<'run, 'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    run: DiscoveryRun<'run, 'reader>,
    cancel: &AtomicBool,
    retiring: &AtomicBool,
    elicitation: Capabilities,
) -> Result<Option<SubscriptionState<'reader>>, DiscoveryFailureError> {
    let bounds = AttemptBounds {
        cancel,
        retiring,
        server_timeout_ms: None,
    };
    connect_server_cancellable(
        server,
        claimed,
        run,
        &bounds,
        elicitation,
        &mut StoredCredentialsSlot::default(),
    )
    .await
}

/// Connects one server within the bounds a pass puts on it.
///
/// A pass either gives every server the same amount of time, in which case the
/// deadline is worked out once here, or gives each of them its own configured
/// startup budget, in which case the attempt works its own deadline out from
/// the server it is opening.
async fn connect_server_cancellable<'run, 'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    run: DiscoveryRun<'run, 'reader>,
    bounds: &AttemptBounds<'_>,
    elicitation: Capabilities,
    stored: &mut StoredCredentialsSlot,
) -> Result<Option<SubscriptionState<'reader>>, DiscoveryFailureError> {
    if server.leased {
        return Ok(None);
    }
    let control = match bounds.server_timeout_ms {
        Some(timeout_ms) => ConnectionControl {
            deadline_ms: Some(startup_deadline_ms(run.seams.clock, timeout_ms)),
            cancel_flag: Some(bounds.cancel),
            lifecycle_cancel_flag: Some(bounds.retiring),
            timeout: ConnectionTimeout::Operation,
        },
        None => ConnectionControl {
            deadline_ms: None,
            cancel_flag: Some(bounds.cancel),
            lifecycle_cancel_flag: Some(bounds.retiring),
            timeout: ConnectionTimeout::Startup,
        },
    };
    connect_server_for_discovery(server, claimed, run, control, elicitation, stored).await
}

impl McpRuntime {
    /// Whether a discovery pass is running right now.
    #[must_use]
    pub fn is_discovering(&self) -> bool {
        self.discovery == DiscoveryState::Loading
    }

    /// Where a discovery pass has got to.
    ///
    /// Nothing here runs while the caller is inside this call, so it answers where the pass
    /// stands and leaves the waiting to whoever is driving it.
    ///
    /// # Errors
    ///
    /// [`DiscoveryHaltedError`] when whoever is waiting gave up, or when the runtime
    /// is retiring and there will be no answer.
    pub fn check_discovery(&self, cancel: Option<&AtomicBool>) -> Result<DiscoveryWait, DiscoveryHaltedError> {
        if !self.is_discovering() {
            return Ok(DiscoveryWait::Finished);
        }
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(DiscoveryHaltedError::Cancelled);
        }
        if self.retiring().load(Ordering::Acquire) {
            return Err(DiscoveryHaltedError::RuntimeUnavailable);
        }
        Ok(DiscoveryWait::StillRunning)
    }

    /// Connects every configured server, giving up if `cancel` is raised.
    ///
    /// A runtime that is already part-way through a pass is left alone, and
    /// nothing comes back from asking.
    pub async fn connect_all_cancellable<'run, 'reader>(
        &mut self,
        run: DiscoveryRun<'run, 'reader>,
        cancel: &AtomicBool,
    ) -> Vec<Option<SubscriptionState<'reader>>> {
        if self.discovery != DiscoveryState::Idle {
            return Vec::new();
        }
        self.discovery = DiscoveryState::Loading;
        let subscriptions = self.connect_all_controlled(run, cancel, None, Phase::All).await;
        self.finish_deferred_discovery();
        self.discovery = DiscoveryState::Complete;
        subscriptions
    }

    /// Connects every configured server.
    pub async fn connect_all<'run, 'reader>(
        &mut self,
        run: DiscoveryRun<'run, 'reader>,
    ) -> Vec<Option<SubscriptionState<'reader>>> {
        let cancel = self.discovery_cancelled();
        cancel.store(false, Ordering::SeqCst);
        self.connect_all_cancellable(run, &cancel).await
    }

    /// Runs a discovery pass, giving every server the same amount of time.
    ///
    /// A runtime already running a pass is left to finish it.
    pub async fn run_discovery<'run, 'reader>(
        &mut self,
        run: DiscoveryRun<'run, 'reader>,
        server_timeout_ms: Option<u32>,
    ) -> Vec<Option<SubscriptionState<'reader>>> {
        if self.discovery != DiscoveryState::Idle {
            return Vec::new();
        }
        self.discovery = DiscoveryState::Loading;
        let cancel = self.discovery_cancelled();
        cancel.store(false, Ordering::SeqCst);
        let subscriptions = self
            .connect_all_controlled(run, &cancel, server_timeout_ms, Phase::All)
            .await;
        self.finish_deferred_discovery();
        self.discovery = DiscoveryState::Complete;
        subscriptions
    }

    /// Connects the servers a one-shot Ask cannot proceed without.
    ///
    /// The rest stay dormant until Ask reaches for MCP itself or hands MCP
    /// authority to a child, at which point [`Self::connect_deferred_for_ask`]
    /// brings them up.
    pub async fn connect_required_for_ask<'run, 'reader>(
        &mut self,
        run: DiscoveryRun<'run, 'reader>,
    ) -> Vec<Option<SubscriptionState<'reader>>> {
        if self.discovery != DiscoveryState::Idle {
            return Vec::new();
        }
        self.discovery = DiscoveryState::Loading;
        let cancel = self.discovery_cancelled();
        cancel.store(false, Ordering::SeqCst);
        let subscriptions = self.connect_all_controlled(run, &cancel, None, Phase::AskStartup).await;
        self.discovery = DiscoveryState::Complete;
        subscriptions
    }

    /// Connects the servers a one-shot Ask left dormant, exactly once.
    ///
    /// # Errors
    ///
    /// [`DeferredHaltedError::RuntimeRetired`] when the runtime is going away, which
    /// it may be by the time anything asks for the dormant servers.
    pub async fn connect_deferred_for_ask<'run, 'reader>(
        &mut self,
        run: DiscoveryRun<'run, 'reader>,
    ) -> Result<DeferredPass<'reader>, DeferredHaltedError> {
        if self.retiring().load(Ordering::Acquire) {
            return Err(DeferredHaltedError::RuntimeRetired);
        }
        match self.deferred_discovery {
            DiscoveryState::Complete => Ok(DeferredPass::AlreadyDone),
            DiscoveryState::Loading => Ok(DeferredPass::UnderWay),
            DiscoveryState::Idle => {
                self.deferred_discovery = DiscoveryState::Loading;
                let cancel = self.discovery_cancelled();
                let subscriptions = self
                    .connect_all_controlled(run, &cancel, None, Phase::AskDeferred)
                    .await;
                self.finish_deferred_discovery();
                Ok(DeferredPass::Ran(subscriptions))
            }
        }
    }

    /// Says the deferred half of startup is over.
    fn finish_deferred_discovery(&mut self) {
        self.deferred_discovery = DiscoveryState::Complete;
    }

    /// Connects every server this phase is for, in the order they are
    /// configured.
    async fn connect_all_controlled<'run, 'reader>(
        &mut self,
        run: DiscoveryRun<'run, 'reader>,
        cancel: &AtomicBool,
        server_timeout_ms: Option<u32>,
        phase: Phase,
    ) -> Vec<Option<SubscriptionState<'reader>>> {
        let mut claimed: HashSet<String> = HashSet::new();
        for server in &self.servers {
            if decide(
                server.config.enabled,
                server.config.required,
                server.config.workspace_admission,
                phase,
            ) != Decision::Deferred
            {
                continue;
            }
            for tool in &server.connection.tool_catalog.tools {
                claimed.insert(tool.prefixed_name.clone());
            }
        }

        let retiring = self.retiring();
        let elicitation = self.elicitation();
        let bounds = AttemptBounds {
            cancel,
            retiring: &retiring,
            server_timeout_ms,
        };
        let server_count = self.servers.len();
        let mut subscriptions = Vec::with_capacity(server_count);
        let mut stored = StoredCredentialsSlot::default();
        for server in &mut self.servers {
            if cancel.load(Ordering::Acquire) {
                while subscriptions.len() < server_count {
                    subscriptions.push(None);
                }
                return subscriptions;
            }
            match decide(
                server.config.enabled,
                server.config.required,
                server.config.workspace_admission,
                phase,
            ) {
                Decision::Disabled => {
                    server.state = ServerState::Disabled;
                    trace_log!(
                        run.tracer,
                        TRACE_SCOPE,
                        "skipped disabled server {}",
                        server.config.name
                    );
                    subscriptions.push(None);
                    continue;
                }
                Decision::Deferred => {
                    subscriptions.push(None);
                    continue;
                }
                Decision::Connect => {}
            }
            match connect_server_cancellable(server, &mut claimed, run, &bounds, elicitation, &mut stored).await {
                Ok(subscription) => subscriptions.push(subscription),
                Err(failure) => {
                    if cancel.load(Ordering::Acquire) {
                        subscriptions.push(None);
                        while subscriptions.len() < server_count {
                            subscriptions.push(None);
                        }
                        return subscriptions;
                    }
                    trace_log!(
                        run.tracer,
                        TRACE_SCOPE,
                        "connection failed for server {}: {}",
                        server.config.name,
                        failure
                    );
                    if server.connection.last_error.is_none() {
                        server.fail(&failure.to_string());
                    } else {
                        server.state = ServerState::Failed;
                    }
                    subscriptions.push(None);
                }
            }
        }
        subscriptions
    }
}

#[cfg(test)]
mod tests;
