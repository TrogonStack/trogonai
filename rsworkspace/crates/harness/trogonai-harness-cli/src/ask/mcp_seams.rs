//! What one headless `trogonai-agent ask` MCP call needs beyond
//! [`trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime`].
//!
//! Mirrors [`trogonai_harness_acp::mcp_session_seams::McpSessionSeams`]: a per-call
//! [`trogonai_harness_mcp::server_runtime::connect::ServerConnect`] and
//! [`trogonai_harness_mcp::server_runtime::discovery_pass::DiscoveryRun`] both need an
//! [`trogonai_harness_mcp::authorization::Authorizer`], a
//! [`trogonai_harness_mcp::credential_store::CredentialStore`], catalog limits, an app
//! version string, and a credential budget. The ACP surface receives those
//! from [`trogonai_harness_acp::native_sessions::McpSeams`] at session open; headless `ask`
//! receives them through [`super::run::RunDeps::mcp_seams`] once
//! [`super::run::build_native_run_deps`] or `crate::entry` can build them
//! from the profile's opened home and secret store. Until entry wires the
//! profile's real secret store, [`super::run::build_native_run_deps`] builds
//! this from whatever [`super::run::RunDeps::host`] and
//! [`super::run::RunDeps::image_snapshot_private_dir`] already carry.

mod constants;

use constants::RETIREMENT_CHANNEL_CAPACITY;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use trogonai_harness_host::CancelToken;
use trogonai_harness_mcp::server_runtime::{
    catalog_snapshot::CatalogSnapshot, runtime::McpTransportRuntime as McpRuntime,
};

use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{Clock, Entropy, HttpTransport, ProcessAttach, SecretStore, Timer};
use trogonai_harness_host_native::NativeProcessAttach;
use trogonai_harness_mcp::authorization::{Authorizer, CommandGrantSource};
use trogonai_harness_mcp::credential_store::{CredentialPublication, CredentialStore};
use trogonai_harness_mcp::features::tools::Limits;

/// The runtime cell, catalog and server configurations a lease was taken
/// against.
#[derive(Clone)]
struct LeasedCatalog {
    owner: Weak<Mutex<Option<McpRuntime>>>,
    catalog: CatalogSnapshot,
    configurations: Vec<trogonai_harness_mcp::server_runtime::catalog::McpServerConfig>,
    workspace_diagnostics: Vec<trogonai_harness_mcp::project_config::WorkspaceDiagnostic>,
    elicitation: trogonai_harness_mcp::elicitation::Capabilities,
    retiring: Arc<AtomicBool>,
    publication: CredentialPublication,
    authorities: Vec<trogonai_harness_mcp::server_runtime::server::ServerAuthority>,
    cancel: CancelToken,
}

impl LeasedCatalog {
    fn retire(&self) {
        self.publication.retire();
        for authority in &self.authorities {
            authority.retire();
        }
    }
}

struct BorrowedServer {
    owner: Weak<Mutex<Option<McpRuntime>>>,
    authority: trogonai_harness_mcp::server_runtime::server::ServerAuthority,
}

/// Tracks which MCP servers and catalogs are leased out of a runtime cell, so a reload or shutdown can retire them.
#[derive(Default)]
pub struct McpLeases {
    shutting_down: AtomicBool,
    catalog: Mutex<Option<LeasedCatalog>>,
    borrowed: Mutex<std::collections::HashMap<u64, BorrowedServer>>,
    retired: Mutex<Vec<trogonai_harness_mcp::server_runtime::server::McpServer>>,
    retiring: Mutex<
        std::collections::HashMap<
            u64,
            std::sync::mpsc::SyncSender<Option<trogonai_harness_mcp::server_runtime::server::McpServer>>,
        >,
    >,
    /// Configuration reloads in progress for each runtime cell.
    pub reloads: Mutex<super::mcp_reload::ReloadCoordinator>,
    pub(crate) legacy_urls: Mutex<trogonai_harness_mcp::legacy_url_registry::LegacyUrlRegistry>,
}

/// What a headless `trogonai-agent ask` MCP connect or call reaches for beyond the runtime cell itself.
pub struct AskMcpSeams {
    /// Leases shared by every call made with these seams.
    pub leases: Arc<McpLeases>,
    /// Starts a child process for stdio servers.
    pub attach: Arc<dyn ProcessAttach>,
    /// Renews the credentials a remote server is reached under.
    pub authorizer: Authorizer,
    /// Where those credentials are kept between connections.
    pub credentials: CredentialStore,
    /// How long a connection may wait on a credential.
    pub credential_budget: Duration,
    /// What a catalog may be made of.
    pub limits: Limits,
    /// The version trogonai names itself by in every handshake.
    pub app_version: String,
    /// HTTP transport the authorizer and MCP connects share.
    pub http: Arc<dyn HttpTransport>,
    /// Clock the authorizer and credential store share.
    pub clock: Arc<dyn Clock>,
    /// Timer the authorizer and credential store share.
    pub timer: Arc<dyn Timer>,
}

impl AskMcpSeams {
    /// Records `runtime`'s whole catalog as leased out of `owner`, retiring a previous lease of another generation.
    pub fn publish_lease(&self, owner: &Arc<Mutex<Option<McpRuntime>>>, runtime: &McpRuntime, cancel: &CancelToken) {
        let mut leased = self
            .leases
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(previous) = leased
            .as_ref()
            .filter(|facts| facts.catalog.runtime_generation() != runtime.generation().get())
        {
            previous.retire();
        }
        *leased = Some(LeasedCatalog {
            owner: Arc::downgrade(owner),
            catalog: CatalogSnapshot::of(runtime),
            configurations: runtime.servers.iter().map(|server| server.config.clone()).collect(),
            workspace_diagnostics: runtime.workspace_diagnostics.clone(),
            elicitation: runtime.elicitation(),
            retiring: runtime.retiring(),
            publication: runtime.credential_publication(),
            authorities: runtime.servers.iter().map(|server| server.authority.clone()).collect(),
            cancel: cancel.clone(),
        });
    }

    /// Whether a whole-runtime lease on `owner` holds any configured server.
    ///
    /// While a lease is out the owner's cell is empty, so this is the only
    /// place the configured roster can be read from.
    pub fn lease_has_configured_servers(&self, owner: &Arc<Mutex<Option<McpRuntime>>>) -> bool {
        self.leases
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|facts| {
                !facts.configurations.is_empty()
                    && facts
                        .owner
                        .upgrade()
                        .is_some_and(|current| Arc::ptr_eq(&current, owner))
            })
    }

    /// Whether `owner`'s whole catalog is currently leased out.
    pub fn has_whole_lease(&self, owner: &Arc<Mutex<Option<McpRuntime>>>) -> bool {
        self.leases
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|facts| {
                facts
                    .owner
                    .upgrade()
                    .is_some_and(|current| Arc::ptr_eq(&current, owner))
            })
    }

    pub(crate) fn redirect_server_retirement(
        &self,
        authority: u64,
    ) -> std::sync::mpsc::Receiver<Option<trogonai_harness_mcp::server_runtime::server::McpServer>> {
        let (send, receive) = std::sync::mpsc::sync_channel(RETIREMENT_CHANNEL_CAPACITY);
        self.leases
            .retiring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(authority, send);
        receive
    }

    pub(crate) fn has_retired_servers(&self) -> bool {
        !self
            .leases
            .retired
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    pub(crate) fn take_retired_servers(&self) -> Vec<trogonai_harness_mcp::server_runtime::server::McpServer> {
        std::mem::take(
            &mut *self
                .leases
                .retired
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Records that a server under `authority` was borrowed out of `owner`.
    pub fn record_authority_lease(
        &self,
        owner: &Arc<Mutex<Option<McpRuntime>>>,
        authority: trogonai_harness_mcp::server_runtime::server::ServerAuthority,
    ) {
        self.leases
            .borrowed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                authority.id(),
                BorrowedServer {
                    owner: Arc::downgrade(owner),
                    authority,
                },
            );
    }

    pub(crate) fn record_server_lease(&self, owner: &Arc<Mutex<Option<McpRuntime>>>, runtime: &McpRuntime) {
        self.record_authority_lease(owner, runtime.servers[0].authority.clone());
    }

    pub(crate) fn has_authority_lease(&self, authority: u64) -> bool {
        self.leases
            .borrowed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&authority)
    }

    /// Forgets the borrowed-server record for `authority_id`.
    pub fn forget_authority_lease(&self, authority_id: u64) {
        self.leases
            .borrowed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&authority_id);
    }

    pub(crate) fn deliver_retired_server(
        &self,
        server: trogonai_harness_mcp::server_runtime::server::McpServer,
    ) -> Option<trogonai_harness_mcp::server_runtime::server::McpServer> {
        let sender = self
            .leases
            .retiring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&server.authority.id());
        if let Some(sender) = sender {
            return sender.send(Some(server)).err().and_then(|error| error.0);
        }
        Some(server)
    }

    /// Retires every lease on `owner` and removes its runtime, closing servers that were already returned.
    pub fn shutdown_runtime(&self, owner: &Arc<Mutex<Option<McpRuntime>>>) -> Option<McpRuntime> {
        self.leases.shutting_down.store(true, Ordering::Release);
        let previous = self.replace_runtime(owner, None);
        self.leases
            .retiring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        for server in self.take_retired_servers() {
            self.close_retired_server(server);
        }
        previous
    }

    fn close_retired_server(&self, server: trogonai_harness_mcp::server_runtime::server::McpServer) {
        TransportCleanup::new(Arc::clone(&self.http), Arc::clone(&self.clock), Arc::clone(&self.timer)).close(server);
    }

    /// Takes back a server after its lease ended, handing it to a waiting reload or keeping it to close.
    pub fn return_retired_server(&self, mut server: trogonai_harness_mcp::server_runtime::server::McpServer) {
        self.forget_authority_lease(server.authority.id());
        server.mark_retiring();
        if let Some(server) = self.deliver_retired_server(server) {
            if self.leases.shutting_down.load(Ordering::Acquire) {
                self.close_retired_server(server);
                return;
            }
            self.leases
                .retired
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(server);
        }
    }

    /// A candidate runtime with the server `name` from `source` removed, retiring that server.
    pub fn without_server(
        &self,
        owner: &Arc<Mutex<Option<McpRuntime>>>,
        name: &str,
        source: trogonai_harness_mcp::contract::ConfigSource,
    ) -> Option<McpRuntime> {
        let mut cell = owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches = |config: &trogonai_harness_mcp::server_runtime::catalog::McpServerConfig| {
            config.name == name && config.source == source
        };
        let mut candidate = if let Some(current) = cell.as_mut() {
            let mut candidate = McpRuntime::new(current.elicitation());
            candidate.workspace_diagnostics = current.workspace_diagnostics.clone();
            for server in &mut current.servers {
                if matches(&server.config) {
                    server.mark_retiring();
                } else {
                    candidate
                        .servers
                        .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                            server.config.clone(),
                        ));
                }
            }
            return Some(candidate);
        } else {
            self.leases
                .catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let facts = candidate.as_mut().filter(|facts| {
            facts
                .owner
                .upgrade()
                .is_some_and(|current| Arc::ptr_eq(&current, owner))
        })?;
        let mut candidate = McpRuntime::new(facts.elicitation);
        candidate.workspace_diagnostics = facts.workspace_diagnostics.clone();
        for (config, authority) in facts.configurations.iter().zip(&facts.authorities) {
            if matches(config) {
                authority.retire();
                facts.catalog.withdraw_authority(authority.id());
            } else {
                candidate
                    .servers
                    .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                        config.clone(),
                    ));
            }
        }
        Some(candidate)
    }

    /// Retires the leased servers of `owner` whose configuration `candidate` no longer carries.
    pub fn retire_changed_whole_lease(&self, owner: &Arc<Mutex<Option<McpRuntime>>>, candidate: Option<&McpRuntime>) {
        let mut leased = self
            .leases
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(facts) = leased.as_mut().filter(|facts| {
            facts
                .owner
                .upgrade()
                .is_some_and(|current| Arc::ptr_eq(&current, owner))
        }) {
            for (config, authority) in facts.configurations.iter().zip(&facts.authorities) {
                if !candidate.is_some_and(|candidate| {
                    candidate.elicitation() == facts.elicitation
                        && candidate.servers.iter().any(|server| {
                            trogonai_harness_mcp::project_config::same_server_config(config, &server.config)
                        })
                }) {
                    authority.retire();
                    facts.catalog.withdraw_authority(authority.id());
                }
            }
        }
    }

    pub(crate) fn refresh_server_lease(&self, owner: &Arc<Mutex<Option<McpRuntime>>>, runtime: &McpRuntime) {
        let mut cell = owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(current) = cell
            .as_mut()
            .filter(|current| current.generation() == runtime.generation())
            && let Some(server) = runtime.servers.first()
            && let Some(placeholder) = current
                .servers
                .iter_mut()
                .find(|placeholder| placeholder.authority.id() == server.authority.id() && placeholder.leased)
        {
            *placeholder = server.lease_placeholder();
        } else {
            runtime.signal_retirement();
        }
    }

    pub(crate) fn return_server_lease(&self, owner: &Arc<Mutex<Option<McpRuntime>>>, mut runtime: McpRuntime) {
        let mut cell = owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(server) = runtime.servers.pop() else {
            return;
        };
        self.leases
            .borrowed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&server.authority.id());
        if let Some(current) = cell
            .as_mut()
            .filter(|current| current.generation() == runtime.generation())
            && let Some(placeholder) = current
                .servers
                .iter_mut()
                .find(|placeholder| placeholder.authority.id() == server.authority.id() && placeholder.leased)
        {
            *placeholder = server;
        } else {
            drop(cell);
            self.return_retired_server(server);
        }
    }

    /// Keeps the current runtime when `candidate` configures the same servers, returning its generation.
    pub fn retain_unchanged_runtime(
        &self,
        owner: &Arc<Mutex<Option<McpRuntime>>>,
        candidate: &McpRuntime,
    ) -> Option<u64> {
        if self
            .leases
            .reloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending(owner)
        {
            return None;
        }
        let mut cell = owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches = |configurations: &[trogonai_harness_mcp::server_runtime::catalog::McpServerConfig]| {
            configurations.len() == candidate.servers.len()
                && candidate.servers.iter().all(|server| {
                    configurations.iter().any(|previous| {
                        previous.name == server.config.name
                            && trogonai_harness_mcp::project_config::same_server_config(previous, &server.config)
                    })
                })
        };
        if let Some(runtime) = cell.as_mut() {
            let configurations: Vec<_> = runtime.servers.iter().map(|server| server.config.clone()).collect();
            if !runtime.retiring().load(Ordering::Acquire)
                && runtime.elicitation() == candidate.elicitation()
                && runtime.servers.iter().all(|server| !server.authority.is_retiring())
                && matches(&configurations)
            {
                runtime.workspace_diagnostics = candidate.workspace_diagnostics.clone();
                return Some(runtime.generation().get());
            }
            return None;
        }
        let mut leased = self
            .leases
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let facts = leased.as_mut()?;
        if facts.retiring.load(Ordering::Acquire)
            || facts.elicitation != candidate.elicitation()
            || facts.authorities.iter().any(|authority| authority.is_retiring())
            || facts.cancel.is_cancelled()
            || !Arc::ptr_eq(&facts.owner.upgrade()?, owner)
            || !matches(&facts.configurations)
        {
            return None;
        }
        facts.workspace_diagnostics = candidate.workspace_diagnostics.clone();
        Some(facts.catalog.runtime_generation())
    }

    /// Puts `replacement` in `owner`'s cell, retiring every lease on the old runtime, and returns the old runtime.
    pub fn replace_runtime(
        &self,
        owner: &Arc<Mutex<Option<McpRuntime>>>,
        replacement: Option<McpRuntime>,
    ) -> Option<McpRuntime> {
        let mut cell = owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut leased = self
            .leases
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(facts) = leased.as_ref().filter(|facts| {
            facts
                .owner
                .upgrade()
                .is_some_and(|current| Arc::ptr_eq(&current, owner))
        }) {
            facts.retire();
            *leased = None;
        }
        for borrowed in self
            .leases
            .borrowed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
        {
            if borrowed
                .owner
                .upgrade()
                .is_some_and(|current| Arc::ptr_eq(&current, owner))
            {
                borrowed.authority.retire();
            }
        }
        *self
            .leases
            .legacy_urls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            trogonai_harness_mcp::legacy_url_registry::LegacyUrlRegistry::new();
        let previous = std::mem::replace(&mut *cell, replacement);
        if let Some(previous) = &previous {
            previous.signal_retirement();
        }
        previous
    }

    pub(crate) fn refresh_lease(
        &self,
        owner: &Arc<Mutex<Option<McpRuntime>>>,
        runtime: &McpRuntime,
        cancel: &CancelToken,
    ) {
        let cell = owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut leased = self
            .leases
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matched = leased.as_mut().filter(|facts| {
            cell.is_none()
                && facts.catalog.runtime_generation() == runtime.generation().get()
                && facts
                    .owner
                    .upgrade()
                    .is_some_and(|current| Arc::ptr_eq(&current, owner))
        });
        if let Some(facts) = matched {
            facts.catalog = CatalogSnapshot::of(runtime);
            facts.elicitation = runtime.elicitation();
            facts.cancel = cancel.clone();
            facts.authorities = runtime.servers.iter().map(|server| server.authority.clone()).collect();
            facts.configurations = runtime.servers.iter().map(|server| server.config.clone()).collect();
        } else {
            runtime.signal_retirement();
        }
    }

    /// Puts a leased runtime back in `owner`'s cell if the lease still matches, otherwise signals it to retire.
    pub fn return_lease(&self, owner: &Arc<Mutex<Option<McpRuntime>>>, mut runtime: McpRuntime) {
        let mut cell = owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut leased = self
            .leases
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matched = leased.take_if(|facts| {
            facts.catalog.runtime_generation() == runtime.generation().get()
                && facts
                    .owner
                    .upgrade()
                    .is_some_and(|current| Arc::ptr_eq(&current, owner))
        });
        if let Some(facts) = matched {
            if cell.is_none() {
                runtime.workspace_diagnostics = facts.workspace_diagnostics;
                *cell = Some(runtime);
            } else {
                runtime.signal_retirement();
            }
        } else {
            runtime.signal_retirement();
        }
    }

    /// The leased catalog of `owner`, while the lease is live and the cell is still empty.
    pub fn leased_catalog(&self, owner: &Arc<Mutex<Option<McpRuntime>>>) -> Option<CatalogSnapshot> {
        let cell = owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let facts = self
            .leases
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        if facts.retiring.load(Ordering::Acquire)
            || facts.cancel.is_cancelled()
            || !Arc::ptr_eq(&facts.owner.upgrade()?, owner)
            || cell.is_some()
        {
            return None;
        }
        Some(facts.catalog)
    }

    /// Scopes the credential store to the given profile directory.
    pub fn with_profile_directory(mut self, profile: trogonai_harness_host::LeafName) -> Self {
        self.credentials = self.credentials.with_profile_directory(profile);
        self
    }

    /// Builds production-shaped seams from the host and home directory a run
    /// already carries.
    #[must_use]
    pub fn new(
        home: Arc<dyn PrivateDirHandle>,
        http: Arc<dyn HttpTransport>,
        secrets: Arc<dyn SecretStore>,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        entropy: Arc<dyn Entropy>,
        app_version: impl Into<String>,
    ) -> Self {
        Self {
            leases: Arc::default(),
            attach: Arc::new(NativeProcessAttach::new()),
            authorizer: Authorizer::new(Arc::clone(&http), clock.clone(), timer.clone(), entropy)
                .with_workload_grant_source(Arc::new(CommandGrantSource::new(Arc::new(
                    trogonai_harness_host_native::NativeProcessSpawn::new(),
                )))),
            credentials: CredentialStore::new(PrivateStore::new(home), secrets, clock.clone(), timer.clone()),
            credential_budget: Duration::from_secs(5),
            limits: Limits::default(),
            app_version: app_version.into(),
            http,
            clock,
            timer,
        }
    }
}

/// Closes retired MCP server transports.
#[derive(Clone)]
pub struct TransportCleanup {
    http: Arc<dyn HttpTransport>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
}

impl TransportCleanup {
    /// Builds a cleanup over the given HTTP transport, clock and timer.
    pub fn new(http: Arc<dyn HttpTransport>, clock: Arc<dyn Clock>, timer: Arc<dyn Timer>) -> Self {
        Self { http, clock, timer }
    }

    /// Marks `server` retiring and disconnects it, blocking until it is closed.
    pub fn close(&self, mut server: trogonai_harness_mcp::server_runtime::server::McpServer) {
        server.mark_retiring();
        futures_executor::block_on(
            server.disconnect_immediate(trogonai_harness_mcp::streamable_http::PostSeams {
                http: self.http.as_ref(),
                clock: self.clock.as_ref(),
                timer: self.timer.as_ref(),
            }),
        );
    }
}
