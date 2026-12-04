//! Writing down what a server said when it refused, so a person can act on it.
//!
//! A refusal carries a `WWW-Authenticate` header naming where the server
//! publishes its metadata and what scope it would have accepted. That is the
//! only moment the runtime learns those things, so the challenge is kept on the server
//! and the server is marked as failed with a message naming the command that
//! fixes it.
//!
//! A refusal that runtime cannot read is kept as an empty challenge rather than
//! discarded. The server still refused, and the state has to say so; what
//! authenticating will need is then discovered rather than read off the header.

use crate::auth_challenge::{Challenge, parse_challenge};
use crate::server_runtime::server::{LegacyUrlWaiters, McpServer};

/// The authenticated identity changed while this was being decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("the authenticated identity is being given up")]
pub struct AuthorityChangedError;

/// Retires every answer that was given under the current identity.
///
/// Advancing the generation is what makes a cached answer, a pending call and
/// a waiting URL stop belonging to anybody: each of them wrote down the
/// generation it was made under, and none of them matches any more.
pub fn advance_auth_generation(server: &mut McpServer, waiters: &dyn LegacyUrlWaiters) {
    server.auth_generation = server.auth_generation.saturating_add(1);
    waiters.cancel_for_server(&server.config.name, server.connection_generation);
}

/// Keeps what a server's refusal said, replacing anything kept before.
///
/// # Errors
///
/// Returns [`AuthorityChangedError`] when the credentials are being given up, in
/// which case nothing about a refusal under them is worth keeping.
pub fn store_pending_challenge(
    server: &mut McpServer,
    challenge: Challenge,
    waiters: &dyn LegacyUrlWaiters,
) -> Result<(), AuthorityChangedError> {
    if server.auth_logout_in_progress {
        return Err(AuthorityChangedError);
    }
    advance_auth_generation(server, waiters);
    server.pending_auth_challenge = Some(challenge);
    Ok(())
}

/// Marks a server as needing authentication, naming what to do about it.
pub fn mark_authentication_required(server: &mut McpServer) {
    let message = format!(
        "Authentication required. Run /mcp auth {}, or configure bearer_token_env.",
        server.config.name
    );
    server.fail(&message);
}

/// Takes in what a refusal said and puts the server into the state it implies.
///
/// # Errors
///
/// Returns [`AuthorityChangedError`] when the credentials are being given up.
pub fn capture_auth_header(
    server: &mut McpServer,
    header: Option<&str>,
    waiters: &dyn LegacyUrlWaiters,
) -> Result<(), AuthorityChangedError> {
    let challenge = header.and_then(|value| parse_challenge(value).ok()).unwrap_or_default();
    store_pending_challenge(server, challenge, waiters)?;
    mark_authentication_required(server);
    Ok(())
}

#[cfg(test)]
mod tests;
