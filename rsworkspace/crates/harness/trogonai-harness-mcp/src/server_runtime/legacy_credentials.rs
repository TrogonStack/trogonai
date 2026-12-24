//! Whether a legacy connection is still being made under the credentials it
//! was opened with.
//!
//! The legacy transports resolve their headers once, when the connection is
//! opened, and keep sending those headers for as long as it lasts. That is
//! fine until the credentials move underneath it: a token refreshed by another
//! caller, a variable changed in the environment, a logout. The connection
//! goes on presenting what it presented at the start, which is either a token
//! the server has stopped accepting or one belonging to somebody else.
//!
//! So before a call goes out, what the headers would resolve to now is compared
//! with what the connection actually holds. A difference means the connection
//! has to be opened again rather than reused.

use trogonai_harness_host::Environment;

use crate::legacy_streamable_http::Version;
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::resolved_headers::{HeaderResolutionError, current_auth_identity};
use crate::server_runtime::server::McpServer;

/// Which of the two legacy wires a server was reached over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyRemoteTransport {
    /// Streamable HTTP, at the revision that was negotiated.
    Http(Version),
    /// Server-sent events.
    Sse,
}

impl LegacyRemoteTransport {
    /// How the transport is named in a trace line.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Http(_) => "http",
            Self::Sse => "sse",
        }
    }
}

/// Whether `server`'s legacy connection is presenting stale credentials.
///
/// A token that is about to expire counts as stale on its own, without
/// comparing anything: it will be refreshed before the next call, and the
/// connection would then be holding the one it replaced.
///
/// # Errors
///
/// Returns [`HeaderResolutionError`] when what the headers resolve to now
/// cannot be worked out at all, which is itself a reason not to reuse the
/// connection.
pub fn legacy_connection_needs_credential_update(
    server: &McpServer,
    environment: &dyn Environment,
    now_ms: i64,
) -> Result<bool, HeaderResolutionError> {
    if let Some(credentials) = server.auth_credentials.as_ref()
        && credentials.needs_refresh(now_ms)
    {
        return Ok(true);
    }
    let current = current_auth_identity(server, environment)?;
    let connected = auth_identity_for_headers(&server.connection.resolved_headers);
    Ok(current != connected)
}

#[cfg(test)]
mod tests;
