//! Opening a connection to a server that speaks over an event stream.
//!
//! The 2024 transport opens a long-lived stream first and only learns where
//! messages may be posted once the server has said so down that stream. The
//! handshake, the listing, and everything after it all ride the one connection
//! that opening produced.
//!
//! There is only one revision this transport speaks, so nothing is negotiated:
//! the initialize request names `2024-11-05` and the answer is checked against
//! it. The catalog is read whole before anything is put onto the server, and
//! only once it is published does the connection become the server's
//! transport, so a handshake that broke halfway leaves nothing connected.

use std::collections::HashSet;

use serde_json::Value;
use trogonai_harness_host::Environment;

use crate::auth_effects::AuthEffectAccess;
use crate::contract::InvalidServerConfigError;
use crate::elicitation::Capabilities;
use crate::features::tools;
use crate::legacy_http_sse::{
    ConnectOptions, Connection as SseConnection, Control as SseControl, HttpSseError,
    PROTOCOL_VERSION as SSE_PROTOCOL_VERSION, RequestOptions as SseRequestOptions, validate_initialize_response,
};
use crate::operation_control::{OperationControl, OperationHaltedError};
use crate::protocol_negotiation::{NegotiationError, Protocol as StdioProtocol};
use crate::server_runtime::auth_challenge_capture::{AuthorityChangedError, capture_auth_header};
use crate::server_runtime::catalog_store::{StoreError, store_protocol_tools};
use crate::server_runtime::connection::{
    ConnectionControl, check_connection_control, connection_attempt_control, startup_deadline_ms,
};
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::handshake::{
    HandshakeError, InstructionsError, parse_server_capabilities_from_response, parse_server_identity,
    parse_server_instructions,
};
use crate::server_runtime::limits::MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES;
use crate::server_runtime::published_tools::ToolPublication;
use crate::server_runtime::request_ids::reserve_http_request_id;
use crate::server_runtime::requests::build_legacy_initialize_request;
use crate::server_runtime::resolved_headers::{HeaderResolutionError, refresh_resolved_headers};
use crate::server_runtime::server::{LegacyUrlWaiters, McpServer, ServerTransport};
use crate::server_runtime::subscription_start::{SubscriptionError, SubscriptionRequest, start_tool_subscription};
use crate::server_runtime::tool_catalog_fetch::{
    LegacyToolCatalogFetch, ToolCatalogError, fetch_legacy_sse_tool_catalog,
};
use crate::stdio::{RequestError, elapsed_millis, elapsed_millis_since_start};
use crate::streamable_http::PostSeams;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

use super::legacy_http_connect::INITIALIZED_NOTIFICATION;

/// Why opening a connection over the event-stream transport did not finish.
#[derive(Debug, thiserror::Error)]
pub enum SseConnectError {
    /// Whoever asked has given up.
    #[error("opening the connection was cancelled")]
    Cancelled,
    /// Opening did not finish in time.
    #[error("opening the connection ran out of time")]
    TimedOut,
    /// The server is not configured with somewhere to reach it.
    #[error(transparent)]
    Config(#[from] InvalidServerConfigError),
    /// The configured headers could not be resolved.
    #[error(transparent)]
    Headers(#[from] HeaderResolutionError),
    /// There were no request ids left to send under.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// The stream, or something sent over it, did not hold up.
    #[error(transparent)]
    Transport(#[from] HttpSseError),
    /// The credentials were given up on while the refusal was being recorded.
    #[error(transparent)]
    Authority(#[from] AuthorityChangedError),
    /// The handshake answer was not the shape a handshake answer has.
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    /// The handshake answer was not a JSON-RPC response at all.
    #[error(transparent)]
    Negotiation(#[from] NegotiationError),
    /// What the server sent as instructions is not something the runtime will take.
    #[error("{0}")]
    Refused(String),
    /// The catalog could not be read.
    #[error(transparent)]
    Catalog(#[from] ToolCatalogError),
    /// The catalog could not be published onto the server.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The change subscription could not be started.
    #[error(transparent)]
    Subscription(#[from] SubscriptionError),
}

impl From<OperationHaltedError> for SseConnectError {
    fn from(halted: OperationHaltedError) -> Self {
        match halted {
            OperationHaltedError::Cancelled(_) => Self::Cancelled,
            OperationHaltedError::TimedOut => Self::TimedOut,
        }
    }
}

/// Everything opening an event-stream connection needs that is not the server.
#[derive(Clone, Copy)]
pub struct SseHandshake<'call> {
    /// How the catalog is put onto the server once it has been read.
    pub publication: &'call ToolPublication<'call>,
    /// Sends each message and watches the clock while it is in flight.
    pub seams: PostSeams<'call>,
    /// When opening must be given up on, and who may say so.
    pub control: ConnectionControl<'call>,
    /// The authority the connection is being opened under.
    pub access: AuthEffectAccess<'call>,
    /// Who is told the credentials are being given up on.
    pub waiters: &'call dyn LegacyUrlWaiters,
    /// Where the configured headers read their values from.
    pub environment: &'call dyn Environment,
    /// The version the runtime names itself by in the handshake.
    pub app_version: &'call str,
    /// How much of a catalog this client is willing to read.
    pub limits: &'call tools::Limits,
}

impl std::fmt::Debug for SseHandshake<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SseHandshake")
            .field("app_version", &self.app_version)
            .finish_non_exhaustive()
    }
}

/// Opens an event-stream connection to a server and publishes what it offers.
///
/// Returns the change subscription opened over the connection, when the server
/// announces anything worth subscribing to.
///
/// # Errors
///
/// [`SseConnectError`] when opening, the handshake, the listing, or publishing
/// what came back did not finish. Whatever names were claimed along the way are
/// given back before the failure is returned. A refusal for want of credentials
/// is recorded on the server first, so whoever asked can go and satisfy it.
pub async fn connect_server_sse<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    handshake: SseHandshake<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, SseConnectError> {
    match shake_hands_and_publish(server, claimed, handshake, reader).await {
        Ok(subscription) => Ok(subscription),
        Err(error) => {
            server.retract_tool_names(claimed);
            server.clear_tools();
            Err(error)
        }
    }
}

/// The whole of opening, without the giving back of claimed names.
async fn shake_hands_and_publish<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    handshake: SseHandshake<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, SseConnectError> {
    let attempt = connection_attempt_control(
        handshake.control,
        server.config.startup_timeout_ms,
        handshake.seams.clock,
    );
    check_connection_control(&attempt, elapsed_millis(handshake.seams.clock))?;
    let deadline_ms = attempt
        .deadline_ms
        .unwrap_or_else(|| startup_deadline_ms(handshake.seams.clock, server.config.startup_timeout_ms));
    let control = SseControl {
        deadline_ms,
        cancel_flag: attempt.cancellation().caller,
        lifecycle_cancel_flag: attempt.cancellation().runtime,
    };

    refresh_resolved_headers(server, handshake.environment)?;
    let url = server.config.remote_url()?.to_owned();
    let headers = server.connection.resolved_headers.clone();
    let opened = SseConnection::connect(
        handshake.seams,
        ConnectOptions {
            url: &url,
            static_headers: &headers,
            initial_max_event_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
            control,
        },
    )
    .await;
    let mut connection = match opened {
        Ok(connection) => connection,
        Err(HttpSseError::McpAuthenticationRequired { challenge }) => {
            capture_auth_header(server, challenge.as_deref(), handshake.waiters)?;
            return Err(HttpSseError::McpAuthenticationRequired { challenge }.into());
        }
        Err(error) => return Err(error.into()),
    };

    let init_id = reserve_http_request_id(server)?;
    let request = build_legacy_initialize_request(
        init_id,
        SSE_PROTOCOL_VERSION,
        None,
        Capabilities::default(),
        handshake.app_version,
    );
    let answered = request_over_stream(&mut connection, handshake, init_id, &request, control).await;
    let response = match answered {
        Ok(response) => response,
        Err(error) => {
            return Err(capture_stream_refusal(server, &connection, handshake, error));
        }
    };

    validate_initialize_response(&response)?;
    server.connection.negotiated_protocol_version = SSE_PROTOCOL_VERSION.to_owned();
    let announced = parse_server_capabilities_from_response(&response)?;
    server.connection.tools_list_changed = announced.tools_list_changed;
    server.connection.capabilities = announced.features;
    if let Some(identity) = parse_server_identity(&response)? {
        server.connection.negotiated_server_name = Some(identity.name);
        server.connection.negotiated_server_version = Some(identity.version);
    }

    let value: Value = serde_json::from_str(&response).map_err(|_| NegotiationError::InvalidJson)?;
    match parse_server_instructions(&value, StdioProtocol::Legacy) {
        Ok(None) => {}
        Ok(instructions) => server.connection.instructions = instructions,
        Err(InstructionsError::Unreadable(error)) => return Err(error.into()),
        Err(refused) => {
            let message = refused.to_string();
            server.fail(&message);
            return Err(SseConnectError::Refused(message));
        }
    }

    if let Err(error) = connection
        .send_notification(handshake.seams, INITIALIZED_NOTIFICATION, control, None)
        .await
    {
        return Err(capture_stream_refusal(server, &connection, handshake, error));
    }

    let catalog = match fetch_legacy_sse_tool_catalog(
        server,
        &mut connection,
        LegacyToolCatalogFetch {
            seams: handshake.seams,
            control: OperationControl {
                sources: attempt.cancellation(),
                deadline_ms,
            },
            access: handshake.access,
            app_version: handshake.app_version,
            limits: handshake.limits,
        },
    )
    .await
    {
        Ok(catalog) => catalog,
        Err(ToolCatalogError::Sse(error)) => {
            return Err(capture_stream_refusal(server, &connection, handshake, error));
        }
        Err(error) => return Err(error.into()),
    };

    let instructions = server.connection.instructions.clone();
    let publication = ToolPublication {
        server_instructions: instructions.as_deref(),
        protocol: StdioProtocol::Legacy,
        ..*handshake.publication
    };
    let auth_identity = auth_identity_for_headers(&server.connection.resolved_headers);
    store_protocol_tools(server, &publication, &catalog, claimed, auth_identity)?;

    server.connection.transport = ServerTransport::LegacySse(Box::new(connection));
    let subscription = start_tool_subscription(server, SubscriptionRequest::default(), reader, publication.tracer)?;
    server.ready(elapsed_millis_since_start(handshake.seams.clock));
    Ok(subscription)
}

/// Sends one request down the stream and waits for its answer.
async fn request_over_stream(
    connection: &mut SseConnection,
    handshake: SseHandshake<'_>,
    request_id: u64,
    body: &str,
    control: SseControl<'_>,
) -> Result<String, HttpSseError> {
    connection
        .request(
            handshake.seams,
            SseRequestOptions {
                request_id,
                body,
                max_frame_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
                control,
                notifications: None,
                precommit: None,
            },
        )
        .await
}

/// Records a refusal for want of credentials, and gives back what to return.
fn capture_stream_refusal(
    server: &mut McpServer,
    connection: &SseConnection,
    handshake: SseHandshake<'_>,
    error: HttpSseError,
) -> SseConnectError {
    if matches!(error, HttpSseError::McpAuthenticationRequired { .. })
        && let Err(changed) = capture_auth_header(server, connection.auth_challenge().as_deref(), handshake.waiters)
    {
        return changed.into();
    }
    error.into()
}

#[cfg(test)]
mod tests;
