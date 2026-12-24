//! Opening a connection to an HTTP server that speaks a superseded revision.
//!
//! A server reached over HTTP that could not be talked to on the current
//! revision is talked to on an older one, and the whole handshake happens over
//! the same transport rather than over a new one: there is no child process to
//! start again, so the revision is simply what the initialize request asks for.
//!
//! What the server settles on is what the catalog is then read under, and the
//! catalog is read whole before anything is put onto the server. Only once it
//! is published does the client that carried the handshake become the server's
//! transport, so a handshake that broke halfway leaves nothing connected.

use std::collections::HashSet;

use serde_json::Value;
use trogonai_harness_host::Environment;

use crate::auth_effects::AuthEffectAccess;
use crate::contract::InvalidServerConfigError;
use crate::elicitation::Capabilities;
use crate::features::tools;
use crate::legacy_streamable_http::{
    Control as LegacyControl, InitializeOptions, LegacyError, Version as LegacyHttpVersion, initialize,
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
    HandshakeError, InstructionsError, legacy_wire_for_http_version, parse_server_capabilities_from_response,
    parse_server_identity, parse_server_instructions,
};
use crate::server_runtime::limits::MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES;
use crate::server_runtime::published_tools::ToolPublication;
use crate::server_runtime::request_ids::HttpRequestIds;
use crate::server_runtime::requests::build_legacy_initialize_request;
use crate::server_runtime::resolved_headers::{HeaderResolutionError, refresh_resolved_headers};
use crate::server_runtime::server::{LegacyUrlWaiters, McpServer, ServerTransport};
use crate::server_runtime::subscription_start::{SubscriptionError, SubscriptionRequest, start_tool_subscription};
use crate::server_runtime::tool_catalog_fetch::{
    LegacyToolCatalogFetch, ToolCatalogError, fetch_legacy_http_tool_catalog,
};
use crate::stdio::{RequestError, elapsed_millis, elapsed_millis_since_start};
use crate::streamable_http::{PostSeams, ResponseLimits};
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

mod constants;
pub(crate) use constants::INITIALIZED_NOTIFICATION;

/// Why a connection to a server on an older revision could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum LegacyHttpConnectError {
    /// Whoever asked for the connection gave up on it.
    #[error("opening the connection was cancelled")]
    Cancelled,
    /// The attempt ran out of the time it was given.
    #[error("opening the connection ran out of time")]
    TimedOut,
    /// The server is not one that can be reached over HTTP.
    #[error(transparent)]
    Config(#[from] InvalidServerConfigError),
    /// The headers this server is reached with could not be worked out.
    #[error(transparent)]
    Headers(#[from] HeaderResolutionError),
    /// There were no request ids left to send under.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// The handshake or a later request did not get an answer.
    #[error(transparent)]
    Transport(#[from] LegacyError),
    /// Somebody else changed who the runtime is to this server mid-handshake.
    #[error(transparent)]
    Authority(#[from] AuthorityChangedError),
    /// The answer was not one a handshake could be read out of.
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    /// The answer was not readable JSON.
    #[error(transparent)]
    Negotiation(#[from] NegotiationError),
    /// The server refused the handshake outright, in its own words.
    #[error("{0}")]
    Refused(String),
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

impl From<OperationHaltedError> for LegacyHttpConnectError {
    fn from(halted: OperationHaltedError) -> Self {
        match halted {
            OperationHaltedError::Cancelled(_) => Self::Cancelled,
            OperationHaltedError::TimedOut => Self::TimedOut,
        }
    }
}

/// Everything one handshake with an older HTTP server needs beyond the server.
#[derive(Clone, Copy)]
pub struct LegacyHttpHandshake<'call> {
    /// How the tools this server publishes are named and reported.
    pub publication: &'call ToolPublication<'call>,
    /// Sends each request and watches the clock while it is in flight.
    pub seams: PostSeams<'call>,
    /// What bounds the whole attempt.
    pub control: ConnectionControl<'call>,
    /// The authority the connection is being opened under.
    pub access: AuthEffectAccess<'call>,
    /// Who is called off when this server stops being who it was.
    pub waiters: &'call dyn LegacyUrlWaiters,
    /// Where the headers that read a variable get their answers.
    pub environment: &'call dyn Environment,
    /// The version the runtime names itself by in the request.
    pub app_version: &'call str,
    /// What a catalog may be made of.
    pub limits: &'call tools::Limits,
    /// What the runtime is willing to be asked.
    pub elicitation: Capabilities,
    /// The revision this handshake asks for.
    pub requested_version: LegacyHttpVersion,
}

impl std::fmt::Debug for LegacyHttpHandshake<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyHttpHandshake")
            .field("app_version", &self.app_version)
            .field("elicitation", &self.elicitation)
            .field("requested_version", &self.requested_version)
            .finish_non_exhaustive()
    }
}

/// Shakes hands with an HTTP server on `requested_version` and publishes what
/// it offers.
///
/// Returns the change subscription opened over the connection, when the server
/// announces anything worth subscribing to.
///
/// # Errors
///
/// [`LegacyHttpConnectError`] when the handshake, the listing, or publishing
/// what came back did not finish. A refusal for want of credentials is
/// recorded on the server before it is returned, so whoever asked can go and
/// satisfy it.
pub async fn connect_server_legacy_http<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    handshake: LegacyHttpHandshake<'_>,
    request_ids: &mut HttpRequestIds<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, LegacyHttpConnectError> {
    refresh_resolved_headers(server, handshake.environment)?;
    let attempt = connection_attempt_control(
        handshake.control,
        server.config.startup_timeout_ms,
        handshake.seams.clock,
    );
    check_connection_control(&attempt, elapsed_millis(handshake.seams.clock))?;
    let deadline_ms = attempt
        .deadline_ms
        .unwrap_or_else(|| startup_deadline_ms(handshake.seams.clock, server.config.startup_timeout_ms));
    let control = LegacyControl {
        deadline_ms,
        deadline_gate: None,
        cancellation: attempt.cancellation(),
    };
    let limits = ResponseLimits {
        max_response_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
        max_event_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
    };

    let init_id = request_ids.reserve(server)?;
    server.http_next_request_id = init_id.checked_add(1).ok_or(RequestError::RequestIdExhausted)?;
    let request = build_legacy_initialize_request(
        init_id,
        handshake.requested_version.as_str(),
        legacy_wire_for_http_version(handshake.requested_version),
        handshake.elicitation,
        handshake.app_version,
    );
    let url = server.config.remote_url()?.to_owned();
    let headers = server.connection.resolved_headers.clone();
    let opened = initialize(
        handshake.seams,
        InitializeOptions {
            url: &url,
            static_headers: &headers,
            request_body: &request,
            request_id: init_id.cast_signed(),
            limits,
            control,
        },
    )
    .await;
    let mut initialized = match opened {
        Ok(initialized) => initialized,
        Err(LegacyError::McpAuthenticationRequired { challenge }) => {
            capture_auth_header(server, challenge.as_deref(), handshake.waiters)?;
            return Err(LegacyError::McpAuthenticationRequired { challenge }.into());
        }
        Err(error) => return Err(error.into()),
    };

    let published = async {
        server.connection.negotiated_protocol_version = initialized.client.version().as_str().to_owned();
        let announced = parse_server_capabilities_from_response(&initialized.response_body)?;
        server.connection.tools_list_changed = announced.tools_list_changed;
        server.connection.capabilities = announced.features;
        if let Some(identity) = parse_server_identity(&initialized.response_body)? {
            server.connection.negotiated_server_name = Some(identity.name);
            server.connection.negotiated_server_version = Some(identity.version);
        }

        let value: Value =
            serde_json::from_str(&initialized.response_body).map_err(|_| NegotiationError::InvalidJson)?;
        match parse_server_instructions(&value, StdioProtocol::Legacy) {
            Ok(None) => {}
            Ok(instructions) => server.connection.instructions = instructions,
            Err(InstructionsError::Unreadable(error)) => return Err(error.into()),
            Err(refused) => {
                let message = refused.to_string();
                server.fail(&message);
                return Err(LegacyHttpConnectError::Refused(message));
            }
        }

        if let Err(error) = initialized
            .client
            .send_notification(handshake.seams, INITIALIZED_NOTIFICATION, control)
            .await
        {
            if matches!(error, LegacyError::McpAuthenticationRequired { .. }) {
                let challenge = initialized.client.copy_auth_challenge();
                capture_auth_header(server, challenge.as_deref(), handshake.waiters)?;
            }
            return Err(error.into());
        }

        let catalog = match fetch_legacy_http_tool_catalog(
            server,
            &initialized.client,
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
            Err(error) => {
                if matches!(
                    error,
                    ToolCatalogError::LegacyTransport(LegacyError::McpAuthenticationRequired { .. })
                ) {
                    let challenge = initialized.client.copy_auth_challenge();
                    capture_auth_header(server, challenge.as_deref(), handshake.waiters)?;
                }
                return Err(error.into());
            }
        };

        let instructions = server.connection.instructions.clone();
        let publication = ToolPublication {
            server_instructions: instructions.as_deref(),
            protocol: StdioProtocol::Legacy,
            ..*handshake.publication
        };
        let auth_identity = auth_identity_for_headers(&server.connection.resolved_headers);
        store_protocol_tools(server, &publication, &catalog, claimed, auth_identity)?;

        Ok::<(), LegacyHttpConnectError>(())
    }
    .await;
    if let Err(error) = published {
        let _ = initialized.client.close(handshake.seams).await;
        return Err(error);
    }

    server.connection.transport = ServerTransport::LegacyHttp(Box::new(initialized.client));
    let subscription = start_tool_subscription(
        server,
        SubscriptionRequest::default(),
        reader,
        handshake.publication.tracer,
    )?;
    server.ready(elapsed_millis_since_start(handshake.seams.clock));
    Ok(subscription)
}

#[cfg(test)]
mod tests;
