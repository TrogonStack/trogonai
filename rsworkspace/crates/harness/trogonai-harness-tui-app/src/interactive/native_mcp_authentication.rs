//! Running one MCP server's interactive authentication on a dedicated OS
//! thread, off the UI thread.
//!
//! Mirrors `native_upgrade.rs`: an owned bundle of `Send` handles is built on
//! the calling thread, moved into a `std::thread::Builder::spawn` closure,
//! and the browser wait runs there under its own `futures_executor::block_on`
//! rather than under the one already driving the UI's call chain.

use std::collections::HashSet;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use async_trait::async_trait;
use std::thread::JoinHandle;
use std::time::Duration;
use trogonai_harness_host::LaunchOutcome;

use trogonai_harness_host::{CancelToken, Clock, Environment, HttpTransport, ProcessAttach, Timer, Tracer, UrlOpener};
use trogonai_harness_host_native::loopback::NativeLoopback;
use trogonai_harness_mcp::access_policy::Target;
use trogonai_harness_mcp::auth::AuthenticationResult;
use trogonai_harness_mcp::auth_effects::AuthEffectAccess;
use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::elicitation::Capabilities;
use trogonai_harness_mcp::features::tools::Limits;
use trogonai_harness_mcp::runtime::Access;
use trogonai_harness_mcp::server_runtime::connect::{BareProtocolDiagnostic, ServerConnect};
use trogonai_harness_mcp::server_runtime::connection::ConnectionControl;
use trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialLifecycle;
use trogonai_harness_mcp::server_runtime::interactive_authentication::{
    InteractiveAuthentication, authenticate_server_controlled,
};
use trogonai_harness_mcp::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use trogonai_harness_mcp::server_runtime::server::{McpServer, NoLegacyUrlWaiters};
use trogonai_harness_mcp::streamable_http::PostSeams;

mod constants;

use constants::ANNOUNCEMENT_CHANNEL_CAPACITY;

/// Owned, `Send` handles the worker thread needs to rebuild the
/// `ServerConnect`/`InteractiveAuthentication` bundles
/// `trogonai_harness_cli::ask::mcp_runtime_adapter` builds from borrowed seams on the UI
/// thread.
pub(super) struct AuthenticationHost {
    pub attach: Arc<dyn ProcessAttach>,
    pub authorizer: Authorizer,
    pub credentials: CredentialStore,
    pub credential_budget: Duration,
    pub limits: Limits,
    pub app_version: String,
    pub http: Arc<dyn HttpTransport>,
    pub clock: Arc<dyn Clock>,
    pub timer: Arc<dyn Timer>,
    pub discovery_cancelled: Arc<AtomicBool>,
    pub retiring_flag: Arc<AtomicBool>,
    pub runtime_generation: u64,
    pub elicitation: Capabilities,
    pub environment: Arc<dyn Environment>,
    pub tracer: Arc<Tracer>,
    pub url_opener: Arc<dyn UrlOpener>,
    pub server_name: String,
    pub cancel: CancelToken,
    pub retiring: bool,
}

/// What the worker thread produced: the server it authenticated against, put
/// back the way `authenticate_server_controlled` left it, and the result of
/// the attempt.
pub(super) struct AuthenticationOutcome {
    pub server: McpServer,
    pub result: Result<AuthenticationResult, String>,
}

async fn run(server: &mut McpServer, host: &AuthenticationHost) -> Result<AuthenticationResult, String> {
    let publication = ToolPublication {
        server_name: "",
        server_instructions: None,
        transport: trogonai_harness_mcp::contract::McpTransport::default(),
        protocol: trogonai_harness_mcp::protocol_negotiation::Protocol::default(),
        reserved: &NoReservedToolNames,
        tracer: host.tracer.as_ref(),
    };
    let lifecycle = CredentialLifecycle {
        authorizer: &host.authorizer,
        store: &host.credentials,
        waiters: &NoLegacyUrlWaiters,
        cancel: &host.cancel,
        budget: host.credential_budget,
    };
    let control = ConnectionControl {
        cancel_flag: Some(host.discovery_cancelled.as_ref()),
        lifecycle_cancel_flag: Some(host.retiring_flag.as_ref()),
        ..ConnectionControl::default()
    };
    let access = AuthEffectAccess {
        access: Access::Unrestricted,
        runtime_generation: host.runtime_generation,
        target: Target::ToolServer(&host.server_name),
    };
    let post = PostSeams {
        http: host.http.as_ref(),
        clock: host.clock.as_ref(),
        timer: host.timer.as_ref(),
    };
    let connect = ServerConnect {
        publication: &publication,
        attach: host.attach.as_ref(),
        seams: post,
        control,
        lifecycle: &lifecycle,
        access,
        waiters: &NoLegacyUrlWaiters,
        environment: host.environment.as_ref(),
        app_version: &host.app_version,
        limits: &host.limits,
        elicitation: host.elicitation,
        diagnostic: &BareProtocolDiagnostic,
    };
    let loopback = NativeLoopback;
    let asking = InteractiveAuthentication {
        opener: host.url_opener.as_ref(),
        loopback: &loopback,
        retiring: host.retiring,
    };
    let mut held = None;
    let mut claimed = HashSet::new();
    authenticate_server_controlled(
        server,
        &mut held,
        &mut claimed,
        connect,
        asking,
        &trogonai_harness_cli::ask::mcp_runtime_adapter::NO_READER_FINISH,
    )
    .await
    .map_err(|error| error.to_string())
}

struct AnnouncingOpener {
    inner: Arc<dyn UrlOpener>,
    announcements: mpsc::SyncSender<String>,
    latest_url: Arc<Mutex<Option<Arc<str>>>>,
    cancel: CancelToken,
}

#[async_trait]
impl UrlOpener for AnnouncingOpener {
    async fn launch(&self, target: &str) -> LaunchOutcome {
        if self.cancel.is_cancelled() {
            return LaunchOutcome::NotLaunched;
        }
        *self
            .latest_url
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::from(target));
        let _ = self.announcements.send(target.to_owned());
        self.inner.launch(target).await
    }
}

struct OutcomeCell {
    value: Mutex<Option<AuthenticationOutcome>>,
    cleanup: trogonai_harness_cli::ask::mcp_seams::TransportCleanup,
}

impl Drop for OutcomeCell {
    fn drop(&mut self) {
        if let Some(outcome) = self
            .value
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            self.cleanup.close(outcome.server);
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct SignInSnapshot {
    pub server_name: String,
    pub source: trogonai_harness_mcp::contract::ConfigSource,
    pub authority: trogonai_harness_mcp::server_runtime::server::ServerAuthority,
    pub url: Option<Arc<str>>,
}

/// A background authentication attempt, polled from the UI thread until its
/// worker thread finishes.
pub(super) struct PendingMcpAuthentication {
    server_name: String,
    runtime_generation: NonZeroU64,
    authority: trogonai_harness_mcp::server_runtime::server::ServerAuthority,
    done: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    outcome: Arc<OutcomeCell>,
    announcements: mpsc::Receiver<String>,
    latest_url: Arc<Mutex<Option<Arc<str>>>>,
    cancel: CancelToken,
    retiring: Arc<AtomicBool>,
}

impl PendingMcpAuthentication {
    /// The server this attempt is authenticating against.
    pub(super) fn server_name(&self) -> &str {
        &self.server_name
    }

    pub(super) fn belongs_to(
        &self,
        runtime: &trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime,
    ) -> bool {
        !self.authority.is_retiring()
            && runtime.generation() == self.runtime_generation
            && runtime
                .servers
                .iter()
                .any(|server| server.config.name == self.server_name && server.authority.id() == self.authority.id())
    }

    pub(super) fn can_announce(&self) -> bool {
        !self.cancel.is_cancelled() && !self.retiring.load(Ordering::Acquire)
    }

    /// URLs from this attempt only; draining never opens another browser.
    pub(super) fn take_announcements(&self) -> Vec<String> {
        let announcements = self.announcements.try_iter().collect();
        if self.can_announce() { announcements } else { Vec::new() }
    }

    pub(super) fn presentation(
        &self,
        runtime: &trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime,
    ) -> Option<SignInSnapshot> {
        if !self.can_announce() || !self.belongs_to(runtime) {
            return None;
        }
        let server = runtime
            .servers
            .iter()
            .find(|server| server.authority.id() == self.authority.id())?;
        Some(SignInSnapshot {
            server_name: self.server_name.clone(),
            source: server.config.source,
            authority: self.authority.clone(),
            url: self
                .latest_url
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        })
    }

    pub(super) fn cancel_if_retired(&self) {
        if self.authority.is_retiring() {
            self.cancel.cancel();
        }
    }

    /// Whether the worker thread has stored its outcome.
    pub(super) fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    pub(super) fn shutdown(mut self, deadline: std::time::Instant) {
        self.cancel.cancel();
        self.authority.retire();
        while !self.is_done() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if self.is_done() {
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
            if let Some(outcome) = self
                .outcome
                .value
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                self.outcome.cleanup.close(outcome.server);
            }
        }
    }

    /// Joins the worker thread and takes its outcome.
    ///
    /// Only meaningful once [`Self::is_done`] answers `true`; called
    /// otherwise, this blocks until the thread finishes. `None` when the
    /// thread ended without storing one, which only a panic in it does.
    pub(super) fn join_and_take(mut self) -> Option<AuthenticationOutcome> {
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        self.outcome
            .value
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

impl Drop for PendingMcpAuthentication {
    fn drop(&mut self) {
        if self.join.is_some() {
            self.cancel.cancel();
            self.authority.retire();
        }
    }
}

/// Spawns the worker thread, or on failure to spawn hands `server` back
/// unauthenticated alongside why, so the caller can restore it in place
/// rather than lose it.
pub(super) fn spawn(
    server_name: String,
    server: McpServer,
    mut host: AuthenticationHost,
) -> Result<PendingMcpAuthentication, Box<(McpServer, String)>> {
    let Some(runtime_generation) = NonZeroU64::new(host.runtime_generation) else {
        return Err(Box::new((server, "the MCP runtime has no live generation".to_owned())));
    };
    let authority = server.authority.clone();
    let (announcements, received) = mpsc::sync_channel(ANNOUNCEMENT_CHANNEL_CAPACITY);
    let latest_url = Arc::new(Mutex::new(None));
    host.url_opener = Arc::new(AnnouncingOpener {
        inner: Arc::clone(&host.url_opener),
        announcements,
        latest_url: Arc::clone(&latest_url),
        cancel: host.cancel.clone(),
    });
    let done = Arc::new(AtomicBool::new(false));
    let outcome = Arc::new(OutcomeCell {
        value: Mutex::new(None),
        cleanup: trogonai_harness_cli::ask::mcp_seams::TransportCleanup::new(
            Arc::clone(&host.http),
            Arc::clone(&host.clock),
            Arc::clone(&host.timer),
        ),
    });
    let cancel = host.cancel.clone();
    let retiring = Arc::clone(&host.retiring_flag);
    let worker_done = Arc::clone(&done);
    let worker_outcome = Arc::clone(&outcome);
    // The server goes to the thread only once it is running, so a thread that
    // never starts leaves it here to hand back.
    let (server_sender, server_receiver) = mpsc::sync_channel::<McpServer>(1);
    let spawned = std::thread::Builder::new()
        .name("trogonai-mcp-authentication".to_owned())
        .spawn(move || {
            let Ok(mut server) = server_receiver.recv() else {
                return;
            };
            let result = futures_executor::block_on(run(&mut server, &host));
            *worker_outcome
                .value
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(AuthenticationOutcome { server, result });
            worker_done.store(true, Ordering::Release);
        });
    let join = match spawned {
        Ok(join) => join,
        Err(error) => return Err(Box::new((server, error.to_string()))),
    };
    if let Err(mpsc::SendError(server)) = server_sender.send(server) {
        let _ = join.join();
        return Err(Box::new((
            server,
            "the MCP authentication thread ended before it started".to_owned(),
        )));
    }
    Ok(PendingMcpAuthentication {
        server_name,
        runtime_generation,
        authority,
        done,
        join: Some(join),
        outcome,
        announcements: received,
        latest_url,
        cancel,
        retiring,
    })
}

#[cfg(test)]
mod menu_sign_in_tests;
