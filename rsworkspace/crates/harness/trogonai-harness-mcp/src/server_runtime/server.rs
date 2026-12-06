//! One configured server, the connection it currently holds, and how a
//! connection is taken away from it.
//!
//! A server outlives its connections. The configuration, the credentials and
//! the counters that hand out request ids belong to the server for as long as
//! it is configured; everything a particular connection produced belongs to
//! that connection and goes when it does. [`ServerConnection`] is that second
//! half, held whole so it can be taken and put back in one move.
//!
//! Two `bool` atomics beside the credentials are gone as well. They existed so
//! a reader could tell whether credentials or a challenge were present without
//! taking the auth lock; here the `Option` itself answers that.

use std::collections::HashSet;

use trogonai_harness_types::SecretBytes;

use crate::auth_challenge::Challenge;
use crate::contract::{EnvVar, HttpHeader};
use crate::credentials::Credentials;
use crate::health::SubscriptionObservation;
use crate::legacy_http_sse::Connection as LegacySseConnection;
use crate::legacy_streamable_http::Client as LegacyHttpClient;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::server_runtime::catalog::{McpServerConfig, ServerCapabilities, ServerState, ToolCatalogSnapshot};
use crate::server_runtime::feature_catalog::FeatureCatalogs;
use crate::server_runtime::resource_read_cache::ResourceReadCache;
use crate::stdio_dispatcher::{Dispatcher, DispatcherSeams};
use crate::streamable_http::PostSeams;

/// Whether a retiring connection is given the chance to finish what it was
/// saying.
///
/// Only the child-process transport can be hurried, so only it reads this; the remote
/// transports are told the session is over either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Shutdown {
    /// Let the server finish the frame it was writing.
    #[default]
    Graceful,
    /// Take it down at once.
    Forced,
    /// Process-exit teardown: kill the child without grace windows.
    Immediate,
}

/// Somewhere to call off the callers waiting on a legacy URL completion.
pub trait LegacyUrlWaiters {
    /// Calls off everyone waiting on a URL from this connection of this
    /// server.
    fn cancel_for_server(&self, server_name: &str, connection_generation: u64);
}

/// Nobody is waiting, so there is nobody to call off.
///
/// A server detached outside a runtime, which is every server in a test and
/// every server reached before one is built, still has to be detached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NoLegacyUrlWaiters;

impl LegacyUrlWaiters for NoLegacyUrlWaiters {
    fn cancel_for_server(&self, _server_name: &str, _connection_generation: u64) {}
}

/// The live transport a server is talking over, if it is talking at all.
///
/// Each is boxed because they are three very different sizes and the enum
/// would otherwise be as large as the largest of them everywhere it is held.
#[derive(Default)]
pub enum ServerTransport {
    /// Nothing is connected.
    #[default]
    Detached,
    /// A child process.
    Stdio(Box<Dispatcher>),
    /// Streamable HTTP on the legacy protocol.
    LegacyHttp(Box<LegacyHttpClient>),
    /// Server-sent events on the legacy protocol.
    LegacySse(Box<LegacySseConnection>),
}

impl std::fmt::Debug for ServerTransport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Detached => "Detached",
            Self::Stdio(_) => "Stdio",
            Self::LegacyHttp(_) => "LegacyHttp",
            Self::LegacySse(_) => "LegacySse",
        })
    }
}

impl ServerTransport {
    /// Whether anything is connected.
    #[must_use]
    pub const fn is_connected(&self) -> bool {
        !matches!(self, Self::Detached)
    }

    /// The child process, when that is what this is.
    #[must_use]
    pub const fn stdio(&self) -> Option<&Dispatcher> {
        match self {
            Self::Stdio(dispatcher) => Some(dispatcher),
            _ => None,
        }
    }

    /// The child process, for the caller that drives it.
    pub const fn stdio_mut(&mut self) -> Option<&mut Dispatcher> {
        match self {
            Self::Stdio(dispatcher) => Some(dispatcher),
            _ => None,
        }
    }

    /// The legacy streamable-HTTP client, when that is what this is.
    #[must_use]
    pub const fn legacy_http(&self) -> Option<&LegacyHttpClient> {
        match self {
            Self::LegacyHttp(client) => Some(client),
            _ => None,
        }
    }

    /// The legacy event-stream connection, when that is what this is.
    #[must_use]
    pub const fn legacy_sse(&self) -> Option<&LegacySseConnection> {
        match self {
            Self::LegacySse(connection) => Some(connection),
            _ => None,
        }
    }

    /// Takes the transport down.
    ///
    /// Whatever the server says about retiring its session is ignored: the
    /// connection is going either way, and there is no longer anybody to tell.
    pub async fn retire(self, shutdown: Shutdown, seams: PostSeams<'_>) {
        match self {
            Self::Detached => {}
            Self::Stdio(dispatcher) => {
                let seams = DispatcherSeams {
                    clock: seams.clock,
                    timer: seams.timer,
                };
                match shutdown {
                    Shutdown::Graceful => dispatcher.shutdown(seams).await,
                    Shutdown::Forced => dispatcher.shutdown_forced(seams).await,
                    Shutdown::Immediate => dispatcher.shutdown_immediate(seams).await,
                }
            }
            Self::LegacyHttp(mut client) => {
                let _ = client.close(seams).await;
            }
            Self::LegacySse(mut connection) => connection.close(),
        }
    }
}

/// Everything one connection to a server produced.
#[derive(Default)]
pub struct ServerConnection {
    /// What the connection is carried over.
    pub transport: ServerTransport,
    /// The headers worked out for this connection, environment lookups and all.
    pub resolved_headers: Vec<HttpHeader>,
    /// The authorization header value, held as a secret so it is overwritten
    /// when the connection goes.
    pub resolved_authorization: Option<SecretBytes>,
    /// The environment a child process was started with.
    pub env: Vec<EnvVar>,
    /// The tools this connection published.
    pub tool_catalog: ToolCatalogSnapshot,
    /// The resources, resource templates and prompts this connection
    /// published.
    pub features: FeatureCatalogs,
    /// The resource reads already answered on this connection.
    pub resource_read_cache: ResourceReadCache,
    /// Why the last attempt on this connection failed.
    pub last_error: Option<String>,
    /// What the server said about using it.
    pub instructions: Option<String>,
    /// The protocol revision the handshake settled on.
    pub negotiated_protocol_version: String,
    /// What the server called itself.
    pub negotiated_server_name: Option<String>,
    /// The version it gave.
    pub negotiated_server_version: Option<String>,
    /// When discovery last succeeded on this connection.
    pub last_successful_discovery_ms: Option<u64>,
    /// When a child process finished starting, on the clock restarts are
    /// counted against.
    pub started_ms: Option<i64>,
    /// Whether the server said its tool list has changed since it was fetched.
    pub tools_list_changed: bool,
    /// What the server said it can do.
    pub capabilities: ServerCapabilities,
    /// What the change subscription on this connection is doing.
    pub subscription: SubscriptionObservation,
}

impl std::fmt::Debug for ServerConnection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ServerConnection")
            .field("transport", &self.transport)
            .field("negotiated_server_name", &self.negotiated_server_name)
            .field("negotiated_protocol_version", &self.negotiated_protocol_version)
            .field("last_error", &self.last_error)
            .field("subscription", &self.subscription)
            .finish_non_exhaustive()
    }
}

impl ServerConnection {
    /// Takes the connection down and lets everything it produced go.
    pub async fn retire(self, shutdown: Shutdown, seams: PostSeams<'_>) {
        self.transport.retire(shutdown, seams).await;
    }

    /// The caches worth keeping when a connection failed rather than ended.
    ///
    /// Resources, resource templates, prompts and answered reads are what the
    /// server published rather than what the connection did, so a connection
    /// that broke is not a reason to make the next one fetch them again. Tools
    /// are not among them: a stale tool is one the model can be asked to call.
    fn feature_caches(&mut self) -> FeatureCaches {
        FeatureCaches {
            features: std::mem::take(&mut self.features),
            resource_read_cache: std::mem::take(&mut self.resource_read_cache),
        }
    }
}

/// What a failed connection leaves behind for the next one.
#[derive(Debug, Default)]
struct FeatureCaches {
    features: FeatureCatalogs,
    resource_read_cache: ResourceReadCache,
}

/// Whether the credentials a server holds can still be presented.
///
/// Credentials the issuer declared dead stay installed so the next
/// authorization can offer their scope, but nothing may count them as
/// authenticating the server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CredentialStanding {
    /// The credentials in hand, if any, are worth presenting.
    #[default]
    Usable,
    /// The issuer refused to renew them and only a person can replace them.
    Rejected,
}

/// One configured server's authority, preserved across transport reconnects.
#[derive(Clone, Debug)]
pub struct ServerAuthority {
    id: std::num::NonZeroU64,
    publication: crate::credential_store::CredentialPublication,
    legacy_url_generation: std::sync::Arc<std::sync::OnceLock<std::num::NonZeroU64>>,
}

impl Default for ServerAuthority {
    fn default() -> Self {
        Self {
            id: crate::server_runtime::limits::allocate_runtime_generation(),
            publication: crate::credential_store::CredentialPublication::default(),
            legacy_url_generation: std::sync::Arc::default(),
        }
    }
}

impl ServerAuthority {
    /// Distinguishes a removed server from a later server with the same name.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id.get()
    }

    pub(crate) fn legacy_url_generation(&self) -> std::sync::Arc<std::sync::OnceLock<std::num::NonZeroU64>> {
        std::sync::Arc::clone(&self.legacy_url_generation)
    }

    /// Durable writes admitted under this configured server.
    #[must_use]
    pub fn credential_publication(&self) -> crate::credential_store::CredentialPublication {
        self.publication.clone()
    }

    /// Whether this configured authority has been withdrawn.
    #[must_use]
    pub fn is_retiring(&self) -> bool {
        self.publication
            .retirement_flag()
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Cancellation shared by work belonging to this configured server.
    #[must_use]
    pub fn retiring(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.publication.retirement_flag()
    }

    /// Revokes pending publication and waits for admitted durable writes.
    pub fn retire(&self) {
        self.publication.retire();
    }
}

/// One configured server.
#[derive(Debug)]
pub struct McpServer {
    /// Authority retained only while this exact server remains configured.
    pub authority: ServerAuthority,
    /// How the server is configured.
    pub config: McpServerConfig,
    /// Everything the current connection produced.
    pub connection: ServerConnection,
    /// The credentials in hand, when any have been obtained.
    pub auth_credentials: Option<Credentials>,
    /// Whether the credentials in hand were loaded from or saved to the store
    /// by this process, so their absence from it means another terminal gave
    /// them up.
    pub auth_credentials_stored: bool,
    /// The refusal the server last sent, when it asked for credentials.
    pub pending_auth_challenge: Option<Challenge>,
    /// Whether the credentials in hand still count.
    pub credential_standing: CredentialStanding,
    /// The next id to put on a request sent over a child process.
    pub next_request_id: u64,
    /// The next id to put on a request sent over HTTP.
    pub http_next_request_id: u64,
    /// The next generation number to hand out.
    pub next_generation: u64,
    /// Which connection the current one is.
    pub connection_generation: u64,
    /// Which catalog generation the current catalogs belong to.
    pub catalog_generation: u64,
    /// How many restarts in a row have failed.
    pub restart_attempts: u8,
    /// The connection the last recovery attempt was made against.
    pub last_recovery_generation: u64,
    /// Which set of credentials is current, so an answer obtained under an
    /// older set can be recognized and dropped.
    pub auth_generation: u64,
    /// Whether credentials are being given up right now.
    pub auth_logout_in_progress: bool,
    /// Where the server stands.
    pub state: ServerState,
    /// Whether this server is being removed from the runtime roster.
    pub retiring: bool,
    /// Whether a single-server connect attempt is in flight.
    pub connecting: bool,
    /// The transport is temporarily owned by an admitted call.
    pub leased: bool,
    /// Which protocol a child process settled on.
    pub stdio_protocol: StdioProtocol,
    /// The next subscription generation to hand out.
    pub next_subscription_generation: u64,
}

impl McpServer {
    /// A configured server nothing has connected to yet.
    #[must_use]
    pub fn configured(config: McpServerConfig) -> Self {
        Self {
            authority: ServerAuthority::default(),
            config,
            connection: ServerConnection::default(),
            auth_credentials: None,
            auth_credentials_stored: false,
            pending_auth_challenge: None,
            credential_standing: CredentialStanding::Usable,
            next_request_id: 1,
            http_next_request_id: 1,
            next_generation: 1,
            connection_generation: 0,
            catalog_generation: 0,
            restart_attempts: 0,
            last_recovery_generation: 0,
            auth_generation: 0,
            auth_logout_in_progress: false,
            state: ServerState::Disconnected,
            retiring: false,
            connecting: false,
            leased: false,
            stdio_protocol: StdioProtocol::Unselected,
            next_subscription_generation: 1,
        }
    }

    /// Keeps published facts resident while one caller owns the transport.
    #[must_use]
    pub fn lease_placeholder(&self) -> Self {
        Self {
            authority: self.authority.clone(),
            config: self.config.clone(),
            connection: ServerConnection {
                transport: ServerTransport::Detached,
                resolved_headers: self.connection.resolved_headers.clone(),
                resolved_authorization: None,
                env: self.connection.env.clone(),
                tool_catalog: self.connection.tool_catalog.clone(),
                features: self.connection.features.clone(),
                resource_read_cache: self.connection.resource_read_cache.clone(),
                last_error: self.connection.last_error.clone(),
                instructions: self.connection.instructions.clone(),
                negotiated_protocol_version: self.connection.negotiated_protocol_version.clone(),
                negotiated_server_name: self.connection.negotiated_server_name.clone(),
                negotiated_server_version: self.connection.negotiated_server_version.clone(),
                last_successful_discovery_ms: self.connection.last_successful_discovery_ms,
                started_ms: self.connection.started_ms,
                tools_list_changed: self.connection.tools_list_changed,
                capabilities: self.connection.capabilities,
                subscription: self.connection.subscription,
            },
            auth_credentials: self.auth_credentials.clone(),
            auth_credentials_stored: self.auth_credentials_stored,
            pending_auth_challenge: self.pending_auth_challenge.clone(),
            credential_standing: self.credential_standing,
            next_request_id: self.next_request_id,
            http_next_request_id: self.http_next_request_id,
            next_generation: self.next_generation,
            connection_generation: self.connection_generation,
            catalog_generation: self.catalog_generation,
            restart_attempts: self.restart_attempts,
            last_recovery_generation: self.last_recovery_generation,
            auth_generation: self.auth_generation,
            auth_logout_in_progress: self.auth_logout_in_progress,
            state: self.state,
            retiring: self.retiring,
            connecting: self.connecting,
            leased: true,
            stdio_protocol: self.stdio_protocol,
            next_subscription_generation: self.next_subscription_generation,
        }
    }

    /// Whether credentials are in hand and still worth presenting.
    #[must_use]
    pub fn has_credentials(&self) -> bool {
        self.auth_credentials.is_some() && self.credential_standing == CredentialStanding::Usable
    }

    /// Whether the server has asked for credentials and not been satisfied.
    #[must_use]
    pub const fn has_challenge(&self) -> bool {
        self.pending_auth_challenge.is_some()
    }

    /// Whether callers may treat this server as part of the published roster.
    ///
    /// Here `connecting` is the startup-in-flight half and `retiring` is the lifetime half.
    #[must_use]
    pub fn is_published(&self) -> bool {
        !self.retiring && !self.connecting && !self.authority.is_retiring()
    }

    /// Marks the server for removal without disconnecting it yet.
    pub fn mark_retiring(&mut self) {
        self.authority.retire();
        self.retiring = true;
    }

    /// Takes the transport away, leaving everything the connection published.
    ///
    /// This is what a disconnect does: what the server said about itself stops
    /// being true the moment nothing is connected, but what it published is
    /// dealt with separately by whoever is disconnecting it.
    pub fn detach_transport(&mut self) -> ServerTransport {
        let transport = std::mem::take(&mut self.connection.transport);
        self.stdio_protocol = StdioProtocol::Unselected;
        self.connection.negotiated_protocol_version = String::new();
        self.connection.negotiated_server_name = None;
        self.connection.negotiated_server_version = None;
        self.connection.tools_list_changed = false;
        self.connection.capabilities = ServerCapabilities::default();
        self.state = ServerState::Disconnected;
        transport
    }

    /// Takes the connection down, letting the server finish.
    pub async fn disconnect(&mut self, seams: PostSeams<'_>) {
        self.disconnect_with(Shutdown::Graceful, seams).await;
    }

    /// Takes the connection down at once.
    pub async fn disconnect_forced(&mut self, seams: PostSeams<'_>) {
        self.disconnect_with(Shutdown::Forced, seams).await;
    }

    /// Teardown after a cancelled startup when there is no session state to flush.
    pub async fn disconnect_immediate(&mut self, seams: PostSeams<'_>) {
        self.disconnect_with(Shutdown::Immediate, seams).await;
    }

    async fn disconnect_with(&mut self, shutdown: Shutdown, seams: PostSeams<'_>) {
        self.stop_subscription();
        self.detach_transport().retire(shutdown, seams).await;
    }

    /// Records that the last attempt failed, and why.
    pub fn fail(&mut self, message: &str) {
        self.connection.last_error = Some(message.to_owned());
        self.state = ServerState::Failed;
    }

    /// Records that the server is connected and answering.
    pub fn ready(&mut self, now_ms: u64) {
        self.connection.last_error = None;
        self.state = ServerState::Ready;
        self.connection.last_successful_discovery_ms = Some(now_ms);
    }

    /// Forgets the change subscription.
    pub fn stop_subscription(&mut self) {
        self.connection.subscription = SubscriptionObservation::default();
    }

    /// Forgets the tools this connection published.
    pub fn clear_tools(&mut self) {
        self.connection.tool_catalog = ToolCatalogSnapshot::default();
    }

    /// Gives back every name this server's tools were taking.
    ///
    /// Two servers may publish a tool by the same name, so the names handed to
    /// the model are claimed from one set. When a server's catalog goes, its
    /// claims go with it.
    pub fn retract_tool_names(&self, claimed: &mut HashSet<String>) {
        for tool in &self.connection.tool_catalog.tools {
            claimed.remove(&tool.prefixed_name);
        }
    }

    /// Takes the whole connection away, leaving the server configured and
    /// disconnected.
    pub fn detach(&mut self) -> ServerConnection {
        self.stdio_protocol = StdioProtocol::Unselected;
        self.state = ServerState::Disconnected;
        std::mem::take(&mut self.connection)
    }

    /// Takes away a connection callers may still be waiting on.
    ///
    /// A caller blocked on a legacy URL completion is waiting on an answer
    /// this connection was going to bring, so it is called off first rather
    /// than left to time out against a connection that no longer exists.
    pub fn detach_published(&mut self, waiters: &dyn LegacyUrlWaiters) -> ServerConnection {
        waiters.cancel_for_server(&self.config.name, self.connection_generation);
        self.detach()
    }

    /// Takes away a connection that failed, keeping what the server published.
    ///
    /// What comes back is what has to be retired. What stays on the server is
    /// what the next connection would only have to fetch again, plus the
    /// identity the server gave, so a server that is briefly unreachable does
    /// not read as an unknown one.
    pub fn detach_failed_keeping_feature_caches(&mut self, waiters: &dyn LegacyUrlWaiters) -> ServerConnection {
        let stdio_protocol = self.stdio_protocol;
        let mut detached = self.detach_published(waiters);
        let caches = detached.feature_caches();
        self.connection.features = caches.features;
        self.connection.resource_read_cache = caches.resource_read_cache;
        self.stdio_protocol = stdio_protocol;
        self.connection.negotiated_protocol_version = std::mem::take(&mut detached.negotiated_protocol_version);
        self.connection.negotiated_server_name = detached.negotiated_server_name.take();
        self.connection.negotiated_server_version = detached.negotiated_server_version.take();
        self.connection.last_successful_discovery_ms = detached.last_successful_discovery_ms;
        self.connection.capabilities = detached.capabilities;
        detached
    }

    /// The server a replacement connection is built on.
    ///
    /// It carries the counters the old connection had reached, so the tools the
    /// new connection publishes and the requests it sends go on from where the
    /// old ones left off rather than starting again and colliding with what is
    /// still out.
    #[must_use]
    pub fn replacement(&self) -> Self {
        let mut connected = Self::configured(self.config.clone());
        connected.auth_credentials = self.auth_credentials.clone();
        connected.credential_standing = self.credential_standing;
        connected.auth_generation = self.auth_generation;
        connected.next_request_id = self.next_request_id;
        connected.http_next_request_id = self.http_next_request_id;
        connected.next_generation = self.next_generation;
        connected.connection_generation = self.connection_generation;
        connected.catalog_generation = self.catalog_generation;
        connected.next_subscription_generation = self.next_subscription_generation;
        connected
    }

    /// Puts a connection made against a copy of this server onto it.
    ///
    /// Connecting is done against a server of its own so a failed attempt
    /// leaves the published one untouched. This is the moment the attempt
    /// becomes the published connection, and it can only happen onto a server
    /// that is not already holding one.
    ///
    /// # Panics
    ///
    /// If this server is still holding a connection, which would be a
    /// connection nothing could ever retire.
    pub fn publish(&mut self, connected: &mut Self) {
        assert!(
            !self.connection.transport.is_connected(),
            "a server that is still connected cannot publish another connection"
        );
        self.connection = std::mem::take(&mut connected.connection);
        self.next_request_id = connected.next_request_id;
        self.http_next_request_id = connected.http_next_request_id;
        self.next_generation = connected.next_generation;
        self.connection_generation = connected.connection_generation;
        self.catalog_generation = connected.catalog_generation;
        self.state = connected.state;
        self.stdio_protocol = connected.stdio_protocol;
        self.next_subscription_generation = connected.next_subscription_generation;
        connected.stdio_protocol = StdioProtocol::Unselected;
        connected.state = ServerState::Disconnected;
    }
}

#[cfg(test)]
mod tests;
