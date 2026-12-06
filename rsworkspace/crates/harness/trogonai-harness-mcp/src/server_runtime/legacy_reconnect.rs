//! Opening a legacy connection again under the credentials that hold now.
//!
//! The two older transports settle their headers once, when the connection is
//! opened, and go on presenting those headers for as long as the connection
//! lasts. A token renewed underneath one of them leaves it holding the token it
//! replaced, and the only way to make it present the new one is to open it
//! again.
//!
//! So the credentials are renewed first, what the headers would resolve to now
//! is compared with what the open connection holds, and a difference is what
//! makes the connection worth replacing. A caller that already knows the
//! connection is finished says so instead, and the comparison is skipped.
//!
//! The replacement is built on a server of its own and only put in place once
//! it has connected and published. A handshake that fails leaves the server
//! exactly as it was, still answering out of the catalog it already had, rather
//! than half-way between two connections.

use std::collections::HashSet;

use crate::operation_control::OperationHaltedError;
use crate::server_runtime::connect::ServerConnect;
use crate::server_runtime::connection::check_connection_control;
use crate::server_runtime::credential_lifecycle::{CredentialError, refresh_shared_credentials};
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::legacy_credentials::LegacyRemoteTransport;
use crate::server_runtime::legacy_http_connect::{
    LegacyHttpConnectError, LegacyHttpHandshake, connect_server_legacy_http,
};
use crate::server_runtime::request_ids::HttpRequestIds;
use crate::server_runtime::resolved_headers::HeaderResolutionError;
use crate::server_runtime::resolved_headers::current_auth_identity;
use crate::server_runtime::server::{McpServer, ServerTransport};
use crate::server_runtime::sse_connect::SseConnectError;
use crate::server_runtime::sse_connect::{SseHandshake, connect_server_sse};
use crate::stdio::elapsed_millis;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

mod constants;
use constants::TRACE_SCOPE;

/// Why a legacy connection was not opened again.
#[derive(Debug, thiserror::Error)]
pub enum ReconnectError {
    /// The credentials could not be renewed first.
    #[error(transparent)]
    Credentials(#[from] CredentialError),
    /// What the headers resolve to now could not be worked out.
    #[error(transparent)]
    Headers(#[from] HeaderResolutionError),
    /// The new streamable-HTTP handshake did not finish.
    #[error(transparent)]
    LegacyHttp(#[from] Box<LegacyHttpConnectError>),
    /// The new event-stream handshake did not finish.
    #[error(transparent)]
    Sse(#[from] Box<SseConnectError>),
    /// Somebody gave up on the attempt.
    #[error("reconnecting was cancelled")]
    Cancelled,
    /// The attempt ran out of time.
    #[error("reconnecting ran out of time")]
    TimedOut,
}

impl From<OperationHaltedError> for ReconnectError {
    fn from(halted: OperationHaltedError) -> Self {
        match halted {
            OperationHaltedError::Cancelled(_) => Self::Cancelled,
            OperationHaltedError::TimedOut => Self::TimedOut,
        }
    }
}

/// Which question a caller is asking about a legacy connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Reconnect {
    /// Replace the connection only when it is presenting credentials that are
    /// no longer the current ones.
    #[default]
    WhenCredentialsChanged,
    /// Replace the connection whatever it is presenting.
    Always,
}

/// Which legacy transport a server currently holds open, when it holds one.
fn open_legacy_transport(transport: &ServerTransport) -> Option<LegacyRemoteTransport> {
    match transport {
        ServerTransport::LegacyHttp(client) => Some(LegacyRemoteTransport::Http(client.version())),
        ServerTransport::LegacySse(_) => Some(LegacyRemoteTransport::Sse),
        ServerTransport::Detached | ServerTransport::Stdio(_) => None,
    }
}

/// Opens `server`'s legacy connection again, when it is worth replacing.
///
/// Returns the change subscription the new connection opened, and `None` both
/// when nothing needed replacing and when the new connection has nothing to
/// subscribe to.
///
/// # Errors
///
/// [`ReconnectError`] when renewing the credentials or the new handshake did not
/// finish. The server is left holding its old connection in that case.
pub async fn reconnect_legacy<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    when: Reconnect,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, ReconnectError> {
    if open_legacy_transport(&server.connection.transport).is_none() {
        return Ok(None);
    }
    refresh_shared_credentials(server, connect.lifecycle, elapsed_millis(connect.seams.clock)).await?;
    let Some(transport) = open_legacy_transport(&server.connection.transport) else {
        return Ok(None);
    };
    if when == Reconnect::WhenCredentialsChanged {
        let current = current_auth_identity(server, connect.environment)?;
        let connected = auth_identity_for_headers(&server.connection.resolved_headers);
        if current == connected {
            return Ok(None);
        }
    }

    let mut connected = server.replacement();

    let subscription = match transport {
        LegacyRemoteTransport::Http(version) => connect_server_legacy_http(
            &mut connected,
            claimed,
            LegacyHttpHandshake {
                publication: connect.publication,
                seams: connect.seams,
                control: connect.control,
                access: connect.access,
                waiters: connect.waiters,
                environment: connect.environment,
                app_version: connect.app_version,
                limits: connect.limits,
                elicitation: connect.elicitation,
                requested_version: version,
            },
            &mut HttpRequestIds::Server,
            reader,
        )
        .await
        .map_err(Box::new)?,
        LegacyRemoteTransport::Sse => connect_server_sse(
            &mut connected,
            claimed,
            SseHandshake {
                publication: connect.publication,
                seams: connect.seams,
                control: connect.control,
                access: connect.access,
                waiters: connect.waiters,
                environment: connect.environment,
                app_version: connect.app_version,
                limits: connect.limits,
            },
            reader,
        )
        .await
        .map_err(Box::new)?,
    };

    check_connection_control(&connect.control, elapsed_millis(connect.seams.clock))?;
    drop(server.detach_published(connect.waiters));
    server.publish(&mut connected);
    trogonai_harness_host::trace_log!(
        connect.publication.tracer,
        TRACE_SCOPE,
        "reconnected legacy transport with refreshed credentials server={} transport={}",
        server.config.name,
        transport.label()
    );
    Ok(subscription)
}

/// Opens a fresh legacy streamable-HTTP connection after the old one's session
/// expired.
///
/// The revision is not renegotiated: a server that expired a session is the
/// same server that agreed to that revision, so the replacement asks for the
/// one the expired connection was speaking. Returns the change subscription the
/// new connection opened, `None` when the server was not holding a legacy
/// streamable-HTTP connection at all or the new one has nothing to subscribe
/// to.
///
/// Here the server is borrowed exclusively for the whole call, so nobody else could have
/// replaced it in the meantime and there is nothing to check.
///
/// # Errors
///
/// [`ReconnectError`] when the new handshake did not finish, in which case the
/// server keeps its expired connection.
pub async fn recover_legacy_http_session<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, ReconnectError> {
    let Some(LegacyRemoteTransport::Http(version)) = open_legacy_transport(&server.connection.transport) else {
        return Ok(None);
    };

    let mut connected = server.replacement();
    let subscription = connect_server_legacy_http(
        &mut connected,
        claimed,
        LegacyHttpHandshake {
            publication: connect.publication,
            seams: connect.seams,
            control: connect.control,
            access: connect.access,
            waiters: connect.waiters,
            environment: connect.environment,
            app_version: connect.app_version,
            limits: connect.limits,
            elicitation: connect.elicitation,
            requested_version: version,
        },
        &mut HttpRequestIds::Server,
        reader,
    )
    .await
    .map_err(Box::new)?;

    check_connection_control(&connect.control, elapsed_millis(connect.seams.clock))?;
    if let Some(expired) = server.connection.transport.legacy_http() {
        expired.retire_expired_session();
    }
    drop(server.detach_published(connect.waiters));
    server.publish(&mut connected);
    trogonai_harness_host::trace_log!(
        connect.publication.tracer,
        TRACE_SCOPE,
        "reinitialized expired legacy HTTP session server={} version={}",
        server.config.name,
        version.as_str()
    );
    Ok(subscription)
}

#[cfg(test)]
mod tests;
