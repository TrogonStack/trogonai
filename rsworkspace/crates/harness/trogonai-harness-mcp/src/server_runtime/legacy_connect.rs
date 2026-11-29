//! Opening a connection to a child process that speaks a superseded revision.
//!
//! A server that will not answer the current handshake is offered older
//! revisions in turn, newest first, until one is accepted or there is nothing
//! older left to offer. Each offer is a fresh child process: a server that hung
//! up rather than answer is a server that is gone, and one that refused is one
//! whose state after refusing is not worth trusting, so the connection is taken
//! down before the next offer rather than reused.
//!
//! The ladder is walked at most as many times as there are revisions, because
//! every step either finishes or offers something strictly older than what was
//! just refused.
//!
//! What the handshake settles is what the catalog is then read under. The
//! revision is not the caller's to choose, so the tool publication handed in is
//! rebuilt here with the revision that was actually agreed and with whatever
//! the server said about itself in the answer that agreed it, rather than with
//! what was known before the handshake began.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::Value;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::{Command, ProcessAttach};

use crate::elicitation::Capabilities;
use crate::features::tools;
use crate::operation_control::OperationHaltedError;
use crate::protocol_negotiation::{
    LegacyInitializeObservation, LegacyInitializeTransition, LegacyStdioVersion, NegotiationError,
    Protocol as StdioProtocol, classify_legacy_initialize_response, decide_legacy_initialize_transition,
};
use crate::server_runtime::catalog::ServerState;
use crate::server_runtime::connection::{ConnectionControl, check_connection_control, connection_attempt_control};
use crate::server_runtime::discovery::{DiscoveryError, ToolDiscovery, discover_server_tools};
use crate::server_runtime::handshake::{
    HandshakeError, InstructionsError, parse_server_capabilities_from_response, parse_server_identity,
    parse_server_instructions,
};
use crate::server_runtime::limits::MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES;
use crate::server_runtime::published_tools::ToolPublication;
use crate::server_runtime::requests::build_legacy_initialize_request;
use crate::server_runtime::server::McpServer;
use crate::server_runtime::spawn::{SpawnError, spawn_stdio_server};
use crate::stdio::{Deadline, RequestError, elapsed_millis};
use crate::stdio_dispatcher::{DispatcherSeams, RequestControl, RequestOptions};
use crate::streamable_http::PostSeams;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

mod constants;
use constants::INITIALIZED_NOTIFICATION;

/// Why a legacy connection could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum LegacyConnectError {
    /// Whoever asked for the connection gave up on it.
    #[error("opening the connection was cancelled")]
    Cancelled,
    /// The attempt ran out of the time it was given.
    #[error("opening the connection ran out of time")]
    TimedOut,
    /// The handshake failed for a reason that leaves nothing to offer again.
    #[error("the server would not initialize")]
    InitFailed,
    /// Every revision the runtime can speak was offered and refused.
    #[error("the server speaks no protocol revision this build can speak")]
    UnsupportedProtocolVersion,
    /// The server answered the handshake with a refusal rather than a result.
    #[error("{0}")]
    Refused(String),
    /// The child process could not be started.
    #[error(transparent)]
    Spawn(#[from] SpawnError),
    /// The server's answer could not be read as a handshake.
    #[error(transparent)]
    Negotiation(#[from] NegotiationError),
    /// The server's answer could not be read for what it announced.
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    /// The connection opened but its catalog could not be read.
    #[error(transparent)]
    Discovery(#[from] DiscoveryError),
}

impl From<OperationHaltedError> for LegacyConnectError {
    fn from(halted: OperationHaltedError) -> Self {
        match halted {
            OperationHaltedError::Cancelled(_) => Self::Cancelled,
            OperationHaltedError::TimedOut => Self::TimedOut,
        }
    }
}

/// Everything opening a legacy connection needs beyond the server itself.
#[derive(Clone, Copy)]
pub struct LegacyHandshake<'call> {
    /// Starts the child process each offer is made to.
    pub attach: &'call dyn ProcessAttach,
    /// The environment the child's own is taken from.
    pub environment: &'call dyn Environment,
    /// The command that child is started from, once per offer.
    pub command: &'call Command,
    /// How the tools this server publishes are named and reported.
    pub publication: &'call ToolPublication<'call>,
    /// The host capabilities the handshake and the disconnects between offers
    /// are carried out with.
    pub post: PostSeams<'call>,
    /// What bounds the whole attempt, before the startup budget is worked out.
    pub control: ConnectionControl<'call>,
    /// The version the runtime reports itself as.
    pub app_version: &'call str,
    /// What a catalog may be made of.
    pub limits: &'call tools::Limits,
    /// The kinds of question the runtime can answer, which the offer announces.
    ///
    /// It is named here, because what the runtime can be asked is not something a server knows.
    pub elicitation: Capabilities,
    /// The newest revision to offer first.
    pub initial_version: LegacyStdioVersion,
}

impl std::fmt::Debug for LegacyHandshake<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyHandshake")
            .field("command", &self.command)
            .field("elicitation", &self.elicitation)
            .field("initial_version", &self.initial_version)
            .finish_non_exhaustive()
    }
}

/// Opens a connection to a stdio server on the newest revision it accepts.
///
/// Returns the change subscription opened over the connection, when the server
/// announces anything worth subscribing to.
///
/// # Errors
///
/// [`LegacyConnectError`] when no revision was accepted, when the attempt was
/// given up on or ran out of time, or when the connection opened but its
/// catalog could not be read.
pub async fn connect_server_legacy<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    handshake: LegacyHandshake<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, LegacyConnectError> {
    let seams = DispatcherSeams {
        clock: handshake.post.clock,
        timer: handshake.post.timer,
    };
    let attempt = connection_attempt_control(handshake.control, server.config.startup_timeout_ms, seams.clock);
    let timeout = Duration::from_millis(server.config.startup_timeout_ms.into());
    let control = RequestControl {
        deadline: attempt
            .deadline_ms
            .map(|deadline_ms| Deadline::at(Duration::from_millis(deadline_ms.max(0).cast_unsigned()))),
        cancel_flag: attempt.cancel_flag,
        lifecycle_cancel_flag: attempt.lifecycle_cancel_flag,
        ..RequestControl::default()
    };

    let mut offered = handshake.initial_version;
    let (response, negotiated) = loop {
        server.disconnect_forced(handshake.post).await;
        check_connection_control(&attempt, elapsed_millis(seams.clock))?;
        spawn_stdio_server(
            server,
            handshake.attach,
            handshake.environment,
            handshake.command.clone(),
        )
        .await?;
        server.stdio_protocol = StdioProtocol::Legacy;

        let dispatcher = server
            .connection
            .transport
            .stdio_mut()
            .ok_or(LegacyConnectError::InitFailed)?;
        let request_id = dispatcher
            .reserve_request_id()
            .map_err(|_| LegacyConnectError::InitFailed)?;
        let request = build_legacy_initialize_request(
            request_id,
            offered.string(),
            offered.wire(),
            handshake.elicitation,
            handshake.app_version,
        );
        let answered = dispatcher
            .request(
                seams,
                RequestOptions {
                    timeout,
                    send_cancellation: false,
                    control,
                    ..RequestOptions::new(request_id, &request, MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES)
                },
            )
            .await;

        let observed = match answered {
            Ok(answer) => {
                let value: Value = serde_json::from_str(&answer).map_err(|_| NegotiationError::InvalidJson)?;
                let observation = classify_legacy_initialize_response(&value, offered)?;
                Observed::Answer(answer, observation)
            }
            Err(RequestError::ConnectionClosed) => Observed::HungUp(LegacyInitializeObservation::ConnectionClosed),
            Err(RequestError::Cancelled) => {
                server.state = ServerState::Failed;
                return Err(LegacyConnectError::Cancelled);
            }
            Err(RequestError::TimedOut) => {
                server.state = ServerState::Failed;
                return Err(LegacyConnectError::TimedOut);
            }
            Err(_) => {
                server.state = ServerState::Failed;
                return Err(LegacyConnectError::InitFailed);
            }
        };

        match decide_legacy_initialize_transition(offered, observed.observation()) {
            LegacyInitializeTransition::Accept(version) => match observed {
                Observed::Answer(answer, _) => break (answer, version),
                Observed::HungUp(_) => {
                    server.state = ServerState::Failed;
                    return Err(LegacyConnectError::InitFailed);
                }
            },
            LegacyInitializeTransition::Retry(next) => offered = next,
            LegacyInitializeTransition::Fail => {
                server.state = ServerState::Failed;
                return Err(match observed {
                    Observed::Answer(..) => LegacyConnectError::UnsupportedProtocolVersion,
                    Observed::HungUp(_) => LegacyConnectError::InitFailed,
                });
            }
        }
    };

    server.connection.negotiated_protocol_version = negotiated.string().to_owned();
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
            return Err(LegacyConnectError::Refused(message));
        }
    }

    let dispatcher = server
        .connection
        .transport
        .stdio_mut()
        .ok_or(LegacyConnectError::InitFailed)?;
    dispatcher
        .send_notification_with_control(seams, INITIALIZED_NOTIFICATION, timeout, control)
        .await
        .map_err(|error| match error {
            RequestError::Cancelled => LegacyConnectError::Cancelled,
            RequestError::TimedOut => LegacyConnectError::TimedOut,
            _ => LegacyConnectError::InitFailed,
        })?;

    let instructions = server.connection.instructions.clone();
    let publication = ToolPublication {
        server_instructions: instructions.as_deref(),
        protocol: StdioProtocol::Legacy,
        ..*handshake.publication
    };
    Ok(discover_server_tools(
        server,
        claimed,
        ToolDiscovery {
            publication: &publication,
            seams,
            control: attempt,
            app_version: handshake.app_version,
            limits: handshake.limits,
        },
        reader,
    )
    .await?)
}

/// What one offer turned into, and the answer it came with when it came with
/// one.
///
/// A server that hung up is telling the runtime something about the revision it was offered, so it goes
/// down the same ladder as a refusal; it just has no answer to keep.
enum Observed {
    Answer(String, LegacyInitializeObservation),
    HungUp(LegacyInitializeObservation),
}

impl Observed {
    const fn observation(&self) -> LegacyInitializeObservation {
        match self {
            Self::Answer(_, observation) | Self::HungUp(observation) => *observation,
        }
    }
}

#[cfg(test)]
mod tests;
