//! Opening a connection to a server reached over HTTP.
//!
//! There is no handshake on the current revision: the runtime asks the server to
//! describe itself and reads the answer. What that answer is decides
//! everything else. A server that describes itself is talked to as it stands;
//! one that refuses the probe by naming an older revision is started again as
//! an older client; one that has nothing at the address at all is also an older
//! client, because the modern probe is a request older servers never had.
//!
//! A server that refuses the probe but names the current revision as supported
//! is asked once more rather than downgraded, because a refusal that names the
//! very revision the request asked for is about the request rather than the
//! revision.
//!
//! Nothing is published until the whole catalog has been read, and a connection
//! that failed anywhere gives back every name it had claimed, so a failed
//! attempt leaves the shared set of names exactly as it found it.

use std::collections::HashSet;

use serde_json::Value;
use trogonai_harness_host::Environment;

use crate::auth_effects::{AuthEffectAccess, AuthRetryPolicy};
use crate::contract::{InvalidServerConfigError, TransportPrecommit};
use crate::elicitation::Capabilities;
use crate::features::tools;
use crate::legacy_streamable_http::PREFERRED_VERSION;
use crate::operation_control::{OperationControl, OperationHaltedError};
use crate::protocol_negotiation::{
    HttpDiscoveryOutcome, MODERN_PROTOCOL_VERSION, NegotiationError, Protocol as StdioProtocol,
    classify_http_discovery_response,
};
use crate::server_runtime::access_guard::ServerAccessPrecommit;
use crate::server_runtime::authenticated_post::{AuthenticatedPostError, PostAuthorization, authenticated_post};
use crate::server_runtime::catalog_store::{StoreError, store_protocol_tools};
use crate::server_runtime::connection::{
    ConnectionControl, check_connection_control, connection_attempt_control, startup_deadline_ms,
};
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::handshake::{
    HandshakeError, InstructionsError, parse_server_capabilities, parse_server_identity, parse_server_instructions,
};
use crate::server_runtime::legacy_http_connect::{
    LegacyHttpConnectError, LegacyHttpHandshake, connect_server_legacy_http,
};
use crate::server_runtime::limits::MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES;
use crate::server_runtime::published_tools::ToolPublication;
use crate::server_runtime::request_ids::HttpRequestIds;
use crate::server_runtime::requests::build_discover_request;
use crate::server_runtime::server::McpServer;
use crate::server_runtime::subscription_start::{SubscriptionError, SubscriptionRequest, start_tool_subscription};
use crate::server_runtime::tool_catalog_fetch::{ToolCatalogError, ToolCatalogFetch, fetch_modern_http_tool_catalog};
use crate::stdio::{elapsed_millis, elapsed_millis_since_start};
use crate::streamable_http::{EventSinks, PostOptions, PostSeams, ResponseLimits, StatusAllowances};
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

/// What the discovery probe would hold the right to publish.
type DiscoveryPrecommit = TransportPrecommit<&'static ServerAccessPrecommit<'static>>;

/// The probe holds no such right: there is nothing to take back once it is out.
const fn unguarded() -> Option<&'static mut DiscoveryPrecommit> {
    None
}

/// Why a connection to a server over HTTP could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum HttpConnectError {
    /// Whoever asked for the connection gave up on it.
    #[error("opening the connection was cancelled")]
    Cancelled,
    /// The attempt ran out of the time it was given.
    #[error("opening the connection ran out of time")]
    TimedOut,
    /// The server is not one that can be reached over HTTP.
    #[error(transparent)]
    Config(#[from] InvalidServerConfigError),
    /// The probe did not get an answer.
    #[error(transparent)]
    Post(#[from] AuthenticatedPostError),
    /// The answer was not readable JSON, or not a readable refusal.
    #[error(transparent)]
    Negotiation(#[from] NegotiationError),
    /// The answer was not one a description could be read out of.
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    /// The server refused the probe in its own words.
    #[error("{0}")]
    Refused(String),
    /// The server answered a refusal that says nothing the runtime can act on.
    #[error("the server answered the probe with a status trogonai cannot read")]
    UnexpectedStatus,
    /// The server speaks no revision this build can speak.
    #[error("the server speaks no protocol revision this build can speak")]
    UnsupportedProtocolVersion,
    /// Starting again as an older client did not work either.
    #[error(transparent)]
    Legacy(#[from] Box<LegacyHttpConnectError>),
    /// The catalog could not be read.
    #[error(transparent)]
    Catalog(#[from] ToolCatalogError),
    /// The catalog could not be put onto the server.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The catalog was published but no subscription could be opened.
    #[error(transparent)]
    Subscription(#[from] SubscriptionError),
}

impl From<OperationHaltedError> for HttpConnectError {
    fn from(halted: OperationHaltedError) -> Self {
        match halted {
            OperationHaltedError::Cancelled(_) => Self::Cancelled,
            OperationHaltedError::TimedOut => Self::TimedOut,
        }
    }
}

impl From<LegacyHttpConnectError> for HttpConnectError {
    fn from(error: LegacyHttpConnectError) -> Self {
        Self::Legacy(Box::new(error))
    }
}

/// Everything opening one HTTP connection needs beyond the server itself.
#[derive(Clone, Copy)]
pub struct HttpHandshake<'call> {
    /// How the tools this server publishes are named and reported.
    pub publication: &'call ToolPublication<'call>,
    /// Sends each request and watches the clock while it is in flight.
    pub seams: PostSeams<'call>,
    /// What bounds the whole attempt.
    pub control: ConnectionControl<'call>,
    /// What renews the credential when the server asks for one.
    pub lifecycle: &'call CredentialLifecycle<'call>,
    /// The authority the connection is being opened under.
    pub access: AuthEffectAccess<'call>,
    /// Where the headers and switches that read a variable get their answers.
    pub environment: &'call dyn Environment,
    /// The version the runtime names itself by in the request.
    pub app_version: &'call str,
    /// What a catalog may be made of.
    pub limits: &'call tools::Limits,
    /// What the runtime is willing to be asked, for a server that turns out to be old.
    pub elicitation: Capabilities,
}

impl std::fmt::Debug for HttpHandshake<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HttpHandshake")
            .field("app_version", &self.app_version)
            .field("access", &self.access)
            .field("elicitation", &self.elicitation)
            .finish_non_exhaustive()
    }
}

/// Opens a connection to a server over HTTP and publishes what it offers.
///
/// Returns the change subscription opened over the connection, when the server
/// announces anything worth subscribing to.
///
/// # Errors
///
/// [`HttpConnectError`] when the server could not be described, could not be
/// listed, or could not be published. Whatever names had been claimed are
/// given back before the failure is returned.
pub async fn connect_server_http<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    handshake: HttpHandshake<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, HttpConnectError> {
    match describe_and_publish(server, claimed, handshake, reader).await {
        Ok(subscription) => Ok(subscription),
        Err(error) => {
            server.retract_tool_names(claimed);
            server.clear_tools();
            Err(error)
        }
    }
}

/// Starts the connection again as a client of the newest superseded revision.
async fn fall_back_to_legacy<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    handshake: HttpHandshake<'_>,
    next_request_id: &mut u64,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, HttpConnectError> {
    Ok(connect_server_legacy_http(
        server,
        claimed,
        LegacyHttpHandshake {
            publication: handshake.publication,
            seams: handshake.seams,
            control: handshake.control,
            access: handshake.access,
            waiters: handshake.lifecycle.waiters,
            environment: handshake.environment,
            app_version: handshake.app_version,
            limits: handshake.limits,
            elicitation: handshake.elicitation,
            requested_version: PREFERRED_VERSION,
        },
        &mut HttpRequestIds::Local(next_request_id),
        reader,
    )
    .await?)
}

/// The whole attempt, without the giving back of names a failure ends in.
async fn describe_and_publish<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    handshake: HttpHandshake<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, HttpConnectError> {
    let attempt = connection_attempt_control(
        handshake.control,
        server.config.startup_timeout_ms,
        handshake.seams.clock,
    );
    check_connection_control(&attempt, elapsed_millis(handshake.seams.clock))?;
    let deadline_ms = attempt
        .deadline_ms
        .unwrap_or_else(|| startup_deadline_ms(handshake.seams.clock, server.config.startup_timeout_ms));
    let post_control = OperationControl {
        sources: attempt.cancellation(),
        deadline_ms,
    };
    let limits = ResponseLimits {
        max_response_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
        max_event_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
    };
    let url = server.config.remote_url()?.to_owned();

    let mut next_request_id = 1_u64;
    let probe_id = next_request_id;
    next_request_id += 1;
    let probe = build_discover_request(probe_id, handshake.app_version);
    let mut answered = authenticated_post(
        server,
        handshake.seams,
        PostOptions {
            url: &url,
            static_headers: &[],
            request_body: &probe,
            input_schema_json: None,
            limits,
            allowances: StatusAllowances {
                version_error: true,
                discovery_mismatch: true,
            },
            sinks: EventSinks {
                progress: None,
                notifications: None,
            },
            long_lived: false,
            control: post_control,
        },
        PostAuthorization {
            lifecycle: handshake.lifecycle,
            access: handshake.access,
            retry_policy: AuthRetryPolicy::Safe,
            environment: handshake.environment,
        },
        unguarded(),
    )
    .await?;

    if answered.response.discovery_mismatch_status {
        return fall_back_to_legacy(server, claimed, handshake, &mut next_request_id, reader).await;
    }

    if answered.response.version_error {
        let refusal: Value =
            serde_json::from_str(&answered.response.body).map_err(|_| NegotiationError::InvalidJson)?;
        match classify_http_discovery_response(&refusal)? {
            HttpDiscoveryOutcome::LegacyFallback => {
                return fall_back_to_legacy(server, claimed, handshake, &mut next_request_id, reader).await;
            }
            HttpDiscoveryOutcome::RetryModern => {
                let retry_id = next_request_id;
                let retry = build_discover_request(retry_id, handshake.app_version);
                answered = authenticated_post(
                    server,
                    handshake.seams,
                    PostOptions {
                        url: &url,
                        static_headers: &[],
                        request_body: &retry,
                        input_schema_json: None,
                        limits,
                        allowances: StatusAllowances::default(),
                        sinks: EventSinks {
                            progress: None,
                            notifications: None,
                        },
                        long_lived: false,
                        control: post_control,
                    },
                    PostAuthorization {
                        lifecycle: handshake.lifecycle,
                        access: handshake.access,
                        retry_policy: AuthRetryPolicy::Safe,
                        environment: handshake.environment,
                    },
                    unguarded(),
                )
                .await?;
                next_request_id += 1;
            }
            HttpDiscoveryOutcome::Modern | HttpDiscoveryOutcome::Unsupported => {
                return Err(HttpConnectError::UnexpectedStatus);
            }
        }
    }

    let described: Value = serde_json::from_str(&answered.response.body).map_err(|_| NegotiationError::InvalidJson)?;
    match classify_http_discovery_response(&described)? {
        HttpDiscoveryOutcome::Modern => {}
        HttpDiscoveryOutcome::LegacyFallback => {
            return fall_back_to_legacy(server, claimed, handshake, &mut next_request_id, reader).await;
        }
        HttpDiscoveryOutcome::RetryModern | HttpDiscoveryOutcome::Unsupported => {
            server.fail(&format!(
                "MCP server does not support protocol version {MODERN_PROTOCOL_VERSION}"
            ));
            return Err(HttpConnectError::UnsupportedProtocolVersion);
        }
    }

    server.connection.negotiated_protocol_version = MODERN_PROTOCOL_VERSION.to_owned();
    let announced = parse_server_capabilities(&described)?;
    server.connection.tools_list_changed = announced.tools_list_changed;
    server.connection.capabilities = announced.features;
    if let Some(identity) = parse_server_identity(&answered.response.body)? {
        server.connection.negotiated_server_name = Some(identity.name);
        server.connection.negotiated_server_version = Some(identity.version);
    }
    match parse_server_instructions(&described, StdioProtocol::Modern) {
        Ok(None) => {}
        Ok(instructions) => server.connection.instructions = instructions,
        Err(InstructionsError::Unreadable(error)) => return Err(error.into()),
        Err(refused) => {
            let message = refused.to_string();
            server.fail(&message);
            return Err(HttpConnectError::Refused(message));
        }
    }

    let fetched = fetch_modern_http_tool_catalog(
        server,
        &mut HttpRequestIds::Local(&mut next_request_id),
        ToolCatalogFetch {
            seams: handshake.seams,
            control: post_control,
            lifecycle: handshake.lifecycle,
            access: handshake.access,
            environment: handshake.environment,
            app_version: handshake.app_version,
            limits: handshake.limits,
        },
    )
    .await?;

    let instructions = server.connection.instructions.clone();
    let publication = ToolPublication {
        server_instructions: instructions.as_deref(),
        protocol: StdioProtocol::Modern,
        ..*handshake.publication
    };
    let auth_identity = fetched
        .auth_identity
        .unwrap_or_else(|| auth_identity_for_headers(&server.connection.resolved_headers));
    store_protocol_tools(server, &publication, &fetched.catalog, claimed, auth_identity)?;
    server.http_next_request_id = next_request_id;
    let subscription = start_tool_subscription(server, SubscriptionRequest::default(), reader, publication.tracer)?;
    server.ready(elapsed_millis_since_start(handshake.seams.clock));
    Ok(subscription)
}

#[cfg(test)]
mod tests;
