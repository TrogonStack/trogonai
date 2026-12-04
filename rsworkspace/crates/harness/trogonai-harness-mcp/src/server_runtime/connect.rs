//! Opening a connection to one configured server, however it is reached.
//!
//! Which of the three transports a server is reached over is the only thing
//! that decides how it is connected to, so this is where that choice is made
//! and nowhere else. Whatever the last attempt left behind, an error message
//! or the instructions the server sent, is cleared first: what comes back from
//! this attempt is what the server is left holding.
//!
//! A child process is the one transport that has a fallback. It is asked what
//! it speaks before anything is offered to it, and a server that does not
//! answer that question at all is one of the older kind, which is offered the
//! revisions it might speak instead. A child that answered but named nothing the runtime
//! speaks is a failure rather than an invitation to keep guessing.

use std::collections::HashSet;

use serde_json::Value;
use trogonai_harness_host::{Command, Environment, ProcessAttach};

use crate::auth_effects::AuthEffectAccess;
use crate::contract::{InvalidServerConfigError, McpTransport};
use crate::elicitation::Capabilities;
use crate::features::tools;
use crate::protocol_negotiation::{
    DiscoveryOutcome, LegacyStdioVersion, MODERN_PROTOCOL_VERSION, NegotiationError, Protocol as StdioProtocol,
    ProtocolError, classify_discovery_response,
};
use crate::server_runtime::connection::{ConnectionControl, check_connection_control, connection_attempt_control};
use crate::server_runtime::credential_lifecycle::{CredentialError, CredentialLifecycle, refresh_shared_credentials};
use crate::server_runtime::discovery::{DiscoveryError, ToolDiscovery, discover_server_tools};
use crate::server_runtime::handshake::{
    HandshakeError, InstructionsError, parse_server_capabilities, parse_server_identity, parse_server_instructions,
};
use crate::server_runtime::http_connect::{HttpConnectError, HttpHandshake, connect_server_http};
use crate::server_runtime::legacy_connect::{LegacyConnectError, LegacyHandshake, connect_server_legacy};
use crate::server_runtime::limits::MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES;
use crate::server_runtime::published_tools::ToolPublication;
use crate::server_runtime::requests::build_discover_request;
use crate::server_runtime::server::{LegacyUrlWaiters, McpServer};
use crate::server_runtime::spawn::{SpawnError, spawn_stdio_server};
use crate::server_runtime::sse_connect::{SseConnectError, SseHandshake, connect_server_sse};
use crate::server_runtime::startup_diagnostic::{describe_rejected_output, describe_stdio_failure};
use crate::stdio::{RequestError, elapsed_millis};
use crate::stdio_dispatcher::{DispatcherSeams, RequestControl, RequestOptions};
use crate::streamable_http::PostSeams;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

/// Renders what a server said when it refused the modern handshake.
pub trait ProtocolDiagnostic {
    /// The message the server is left holding for this refusal.
    fn describe(&self, refusal: &ProtocolError<'_>) -> String;
}

/// A renderer that writes the code and the message and nothing else.
///
/// A caller that has no renderer of its own still leaves something readable on
/// the server. It does no masking, so it is for callers whose refusals are not
/// going anywhere near a model.
#[derive(Clone, Copy, Debug, Default)]
pub struct BareProtocolDiagnostic;

impl ProtocolDiagnostic for BareProtocolDiagnostic {
    fn describe(&self, refusal: &ProtocolError<'_>) -> String {
        format!("MCP protocol error {}: {}", refusal.code, refusal.message)
    }
}

/// Why a server could not be connected to.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// Whoever asked has given up.
    #[error("opening the connection was cancelled")]
    Cancelled,
    /// Opening did not finish in time.
    #[error("opening the connection ran out of time")]
    TimedOut,
    /// The server is not configured with anything to reach it by.
    #[error(transparent)]
    Config(#[from] InvalidServerConfigError),
    /// The credential the connection would be opened under could not be
    /// renewed.
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// The event-stream connection could not be opened.
    #[error(transparent)]
    Sse(Box<SseConnectError>),
    /// The HTTP connection could not be opened.
    #[error(transparent)]
    Http(Box<HttpConnectError>),
    /// The older child-process handshake did not settle on anything.
    #[error(transparent)]
    Legacy(Box<LegacyConnectError>),
    /// The child process could not be started.
    #[error(transparent)]
    Spawn(#[from] SpawnError),
    /// The child process was asked what it speaks and did not answer.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// What the child answered was not a JSON-RPC response.
    #[error(transparent)]
    Negotiation(#[from] NegotiationError),
    /// What the child answered was not the shape a handshake answer has.
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    /// What the server sent as instructions is not something the runtime will take.
    #[error("{0}")]
    Refused(String),
    /// The server refused the handshake as a modern server, which is a failure
    /// rather than an invitation to offer it anything older.
    #[error("{0}")]
    ProtocolError(String),
    /// Nothing the server named is anything the runtime can speak.
    #[error("the server speaks no protocol revision this build can speak")]
    UnsupportedProtocolVersion,
    /// The connection opened but its catalog could not be read.
    #[error(transparent)]
    Discovery(#[from] DiscoveryError),
}

impl From<SseConnectError> for ConnectError {
    fn from(error: SseConnectError) -> Self {
        Self::Sse(Box::new(error))
    }
}

impl From<HttpConnectError> for ConnectError {
    fn from(error: HttpConnectError) -> Self {
        Self::Http(Box::new(error))
    }
}

impl From<LegacyConnectError> for ConnectError {
    fn from(error: LegacyConnectError) -> Self {
        Self::Legacy(Box::new(error))
    }
}

impl From<crate::operation_control::OperationHaltedError> for ConnectError {
    fn from(halted: crate::operation_control::OperationHaltedError) -> Self {
        match halted {
            crate::operation_control::OperationHaltedError::Cancelled(_) => Self::Cancelled,
            crate::operation_control::OperationHaltedError::TimedOut => Self::TimedOut,
        }
    }
}

/// Everything opening a connection needs that is not the server itself.
#[derive(Clone, Copy)]
pub struct ServerConnect<'call> {
    /// How the tools this server publishes are named and reported.
    pub publication: &'call ToolPublication<'call>,
    /// Starts the child process, for a server that is one.
    pub attach: &'call dyn ProcessAttach,
    /// Carries messages and watches the clock while they are in flight.
    pub seams: PostSeams<'call>,
    /// What bounds the whole attempt.
    pub control: ConnectionControl<'call>,
    /// What renews the credential a remote server is reached under.
    pub lifecycle: &'call CredentialLifecycle<'call>,
    /// The authority the connection is being opened under.
    pub access: AuthEffectAccess<'call>,
    /// Who is told the credentials are being given up on.
    pub waiters: &'call dyn LegacyUrlWaiters,
    /// Where the configured headers read their values from.
    pub environment: &'call dyn Environment,
    /// The version the runtime names itself by in the handshake.
    pub app_version: &'call str,
    /// What a catalog may be made of.
    pub limits: &'call tools::Limits,
    /// The kinds of question the runtime can answer, which the handshake announces.
    pub elicitation: Capabilities,
    /// Renders a modern refusal into what the server is left holding.
    pub diagnostic: &'call dyn ProtocolDiagnostic,
}

impl std::fmt::Debug for ServerConnect<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ServerConnect")
            .field("app_version", &self.app_version)
            .field("elicitation", &self.elicitation)
            .finish_non_exhaustive()
    }
}

/// Opens a connection to `server` over whichever transport it is configured
/// for, and publishes what it offers.
///
/// Returns the change subscription opened over the connection, when the server
/// announces anything worth subscribing to.
///
/// # Errors
///
/// [`ConnectError`] when the attempt was given up on, when the transport would
/// not open, when nothing the server speaks is anything the runtime speaks, or when the
/// catalog could not be read or published.
pub async fn connect_server<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, ConnectError> {
    check_connection_control(&connect.control, elapsed_millis(connect.seams.clock))?;
    server.connection.last_error = None;
    server.connection.instructions = None;

    match server.config.transport {
        McpTransport::Sse => connect_over_stream(server, claimed, connect, reader).await,
        McpTransport::Http => Ok(connect_server_http(
            server,
            claimed,
            HttpHandshake {
                publication: connect.publication,
                seams: connect.seams,
                control: connect.control,
                lifecycle: connect.lifecycle,
                access: connect.access,
                environment: connect.environment,
                app_version: connect.app_version,
                limits: connect.limits,
                elicitation: connect.elicitation,
            },
            reader,
        )
        .await?),
        McpTransport::Stdio => {
            let outcome = connect_over_pipes(server, claimed, connect, reader).await;
            if let Err(ConnectError::Cancelled) = outcome {
                server.disconnect_immediate(connect.seams).await;
            } else if let Err(error) = &outcome {
                if server.connection.last_error.is_none() {
                    server.fail(&stdio_startup_failure(error, server));
                }
                server.disconnect_forced(connect.seams).await;
            } else {
                server.connection.started_ms = Some(elapsed_millis(connect.seams.clock));
            }
            outcome
        }
    }
}

/// What a stdio connect failure is left holding, enriched with whatever the
/// child said about itself before the connection is torn down.
///
/// Rejected output is untrusted text the child wrote on standard output that
/// was not a JSON-RPC frame; it is reported ahead of the child's standard
/// error because it is the more specific of the two when both are present. A
/// server with no dispatcher to ask, because it never got as far as starting
/// one, is left with the bare error.
fn stdio_startup_failure(error: &ConnectError, server: &McpServer) -> String {
    let base = error.to_string();
    let Some(dispatcher) = server.connection.transport.stdio() else {
        return base;
    };
    let base = match dispatcher.rejected_output() {
        Some(rejected) => format!("{base}; {}", describe_rejected_output(&rejected)),
        None => base,
    };
    describe_stdio_failure(&base, &dispatcher.child_diagnostics())
}

/// Opens the event-stream transport, renewing the credential first.
async fn connect_over_stream<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, ConnectError> {
    let attempt = connection_attempt_control(connect.control, server.config.startup_timeout_ms, connect.seams.clock);
    check_connection_control(&attempt, elapsed_millis(connect.seams.clock))?;
    if let Err(error) = refresh_shared_credentials(server, connect.lifecycle, elapsed_millis(connect.seams.clock)).await
    {
        server.retract_tool_names(claimed);
        server.clear_tools();
        return Err(error.into());
    }
    Ok(connect_server_sse(
        server,
        claimed,
        SseHandshake {
            publication: connect.publication,
            seams: connect.seams,
            control: attempt,
            access: connect.access,
            waiters: connect.waiters,
            environment: connect.environment,
            app_version: connect.app_version,
            limits: connect.limits,
        },
        reader,
    )
    .await?)
}

/// Starts the child process and settles on what it speaks.
async fn connect_over_pipes<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, ConnectError> {
    let attempt = connection_attempt_control(connect.control, server.config.startup_timeout_ms, connect.seams.clock);
    check_connection_control(&attempt, elapsed_millis(connect.seams.clock))?;

    let mut command = Command::new(server.config.stdio_command()?);
    for argument in &server.config.args {
        command = command.arg(argument);
    }
    server.connection.env = server.config.env.clone();

    let seams = DispatcherSeams {
        clock: connect.seams.clock,
        timer: connect.seams.timer,
    };
    let control = RequestControl {
        cancel_flag: attempt.cancel_flag,
        lifecycle_cancel_flag: attempt.lifecycle_cancel_flag,
        ..RequestControl::default()
    };

    spawn_stdio_server(server, connect.attach, connect.environment, command.clone()).await?;
    let dispatcher = server
        .connection
        .transport
        .stdio_mut()
        .ok_or(RequestError::ConnectionClosed)?;
    let discover_id = dispatcher.reserve_request_id()?;
    let discover_request = build_discover_request(discover_id, connect.app_version);
    let answered = dispatcher
        .request(
            seams,
            RequestOptions {
                send_cancellation: false,
                control,
                ..RequestOptions::new(discover_id, &discover_request, MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES)
            },
        )
        .await;

    let response = match answered {
        Ok(response) => response,
        Err(RequestError::TimedOut | RequestError::ConnectionClosed) => {
            check_connection_control(&connect.control, elapsed_millis(connect.seams.clock))?;
            return offer_older_revisions(
                server,
                claimed,
                connect,
                &command,
                LegacyStdioVersion::V20241105,
                reader,
            )
            .await;
        }
        Err(error) => return Err(error.into()),
    };

    let described: Value = serde_json::from_str(&response).map_err(|_| NegotiationError::InvalidJson)?;
    match classify_discovery_response(&described)? {
        DiscoveryOutcome::Modern => {}
        DiscoveryOutcome::LegacyFallback(version) => {
            return offer_older_revisions(server, claimed, connect, &command, version, reader).await;
        }
        DiscoveryOutcome::Unsupported => {
            server.fail(&format!(
                "MCP server does not support protocol version {MODERN_PROTOCOL_VERSION}"
            ));
            return Err(ConnectError::UnsupportedProtocolVersion);
        }
        DiscoveryOutcome::ModernProtocolError(refusal) => {
            let message = connect.diagnostic.describe(&refusal);
            server.fail(&message);
            return Err(ConnectError::ProtocolError(message));
        }
    }

    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.negotiated_protocol_version = MODERN_PROTOCOL_VERSION.to_owned();
    let announced = parse_server_capabilities(&described)?;
    server.connection.tools_list_changed = announced.tools_list_changed;
    server.connection.capabilities = announced.features;
    if let Some(identity) = parse_server_identity(&response)? {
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
            return Err(ConnectError::Refused(message));
        }
    }

    let instructions = server.connection.instructions.clone();
    let publication = ToolPublication {
        server_instructions: instructions.as_deref(),
        protocol: StdioProtocol::Modern,
        ..*connect.publication
    };
    Ok(discover_server_tools(
        server,
        claimed,
        ToolDiscovery {
            publication: &publication,
            seams,
            control: attempt,
            app_version: connect.app_version,
            limits: connect.limits,
        },
        reader,
    )
    .await?)
}

/// Starts the child again and offers it the revisions it might speak.
async fn offer_older_revisions<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    command: &Command,
    initial_version: LegacyStdioVersion,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, ConnectError> {
    Ok(connect_server_legacy(
        server,
        claimed,
        LegacyHandshake {
            attach: connect.attach,
            environment: connect.environment,
            command,
            publication: connect.publication,
            post: connect.seams,
            control: connect.control,
            app_version: connect.app_version,
            limits: connect.limits,
            elicitation: connect.elicitation,
            initial_version,
        },
        reader,
    )
    .await?)
}

#[cfg(test)]
mod tests;
