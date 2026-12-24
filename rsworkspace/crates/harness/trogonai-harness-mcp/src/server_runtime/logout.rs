//! Giving up a server's credentials without losing them if it goes wrong.
//!
//! Logging out of a server is not one step. The credentials have to stop being
//! presented before anything is revoked, the server has to be told, and if
//! telling it fails the credentials have to go back exactly as they were. So
//! they are taken off the server first and held in a value, and putting them
//! back is what happens to that value when the rest did not work out.

use crate::auth_challenge::Challenge;
use crate::authorization::AuthorizationError;
use crate::contract::McpTransport;
use crate::credential_store::StoreError;
use crate::credentials::Credentials;
use crate::server_runtime::auth_challenge_capture::advance_auth_generation;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::legacy_completion_routing::{LegacyUrlTracking, replay_logout_fenced};
use crate::server_runtime::legacy_url_registry::RuntimeStatus;
use crate::server_runtime::server::{LegacyUrlWaiters, McpServer, ServerTransport, Shutdown};
use crate::streamable_http::PostSeams;
use crate::tool_subscription::SubscriptionState;

mod constants;
pub(crate) use crate::server_runtime::credential_lifecycle::LOGGED_OUT;

/// What logging out of a server came to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LogoutResult {
    /// Whether there were credentials on this machine to remove.
    pub removed: bool,
    /// Whether the server was told and would not say it worked.
    pub revocation_failed: bool,
}

/// The credentials a server had, held while it is being logged out.
///
/// Nothing else can produce one, so holding one is proof that the server it
/// came from is mid-logout and presenting nothing.
#[derive(Debug)]
pub struct DetachedLogoutAuth {
    credentials: Option<Credentials>,
    challenge: Option<Challenge>,
}

impl DetachedLogoutAuth {
    /// Whether there were credentials to give up at all.
    #[must_use]
    pub const fn had_credentials(&self) -> bool {
        self.credentials.is_some()
    }

    /// The credentials, for telling the server they are being given up.
    #[must_use]
    pub const fn credentials(&self) -> Option<&Credentials> {
        self.credentials.as_ref()
    }

    /// Puts everything back and lets the server present it again.
    ///
    /// Here it cannot be otherwise: this value exists only because [`detach_auth_for_logout`]
    /// made both true, and using it uses it up.
    pub fn restore(self, server: &mut McpServer) {
        server.auth_credentials = self.credentials;
        server.pending_auth_challenge = self.challenge;
        server.auth_logout_in_progress = false;
    }
}

/// Takes a server's credentials off it so a logout can proceed.
///
/// Returns nothing when a logout is already running, because the credentials
/// are already off and whoever took them is the one that has to put them back.
pub fn detach_auth_for_logout(server: &mut McpServer) -> Option<DetachedLogoutAuth> {
    if server.auth_logout_in_progress {
        return None;
    }
    server.auth_logout_in_progress = true;
    Some(DetachedLogoutAuth {
        credentials: server.auth_credentials.take(),
        challenge: server.pending_auth_challenge.take(),
    })
}

/// Why a server cannot be the one being authenticated against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum AuthenticationServerError {
    /// Servers are being discovered, so the list is moving.
    #[error("servers are still being discovered")]
    DiscoveryInProgress,
    /// No server is configured under that name.
    #[error("no such MCP server is configured")]
    ServerNotFound,
    /// The server is a child process, which has nothing to authenticate to.
    #[error("only remote MCP servers can be authenticated")]
    NotRemote,
}

/// The server an authentication is about, when it can be one.
///
/// Here the lookup has already happened, so a caller that found nothing has nothing to ask
/// about and a caller that found one cannot be handed a different one.
///
/// # Errors
///
/// Returns [`AuthenticationServerError`] when the list is moving, when no such
/// server is configured, or when the one named is a child process.
pub fn authentication_server(
    server: Option<&McpServer>,
    discovering: bool,
) -> Result<&McpServer, AuthenticationServerError> {
    if discovering {
        return Err(AuthenticationServerError::DiscoveryInProgress);
    }
    let server = server.ok_or(AuthenticationServerError::ServerNotFound)?;
    if server.config.transport == McpTransport::Stdio {
        return Err(AuthenticationServerError::NotRemote);
    }
    Ok(server)
}

/// Why what an interactive authentication produced may not be published.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum PublicationRefusedError {
    /// The runtime is being retired, so nothing is worth publishing.
    #[error("the runtime is being retired")]
    Retiring,
    /// Somebody else changed the server's credentials while this ran.
    #[error("the authenticated identity changed while authenticating")]
    AuthorityChanged,
}

/// The name this error type had before error types carried the `Error` suffix.
pub type PublicationRefused = PublicationRefusedError;

/// Whether credentials an interactive authentication produced may be published.
///
/// An interactive authentication takes as long as a person takes, and in that
/// time the same server can be logged out of or authenticated again by somebody
/// else. Publishing then would put back credentials nobody asked for, so the
/// generation the run started under has to still be the server's.
///
/// # Errors
///
/// Returns [`PublicationRefusedError`] when the runtime is retiring or the server's
/// authenticated identity moved while the run was happening.
pub fn validate_interactive_auth_publication(
    server: &McpServer,
    generation: u64,
    retiring: bool,
) -> Result<(), PublicationRefusedError> {
    if retiring {
        return Err(PublicationRefusedError::Retiring);
    }
    if server.auth_logout_in_progress || server.auth_generation != generation {
        return Err(PublicationRefusedError::AuthorityChanged);
    }
    Ok(())
}

/// Puts a server's credentials back after a logout that did not go through.
///
/// The answers a logout fenced are replayed as the credentials go back on: they
/// were held rather than dropped precisely because the credentials they were
/// asked under might return, and this is that.
pub fn restore_auth_after_logout(
    tracking: &mut LegacyUrlTracking<'_, '_>,
    server: &mut McpServer,
    auth: DetachedLogoutAuth,
    status: RuntimeStatus,
    now_ms: i64,
) {
    auth.restore(server);
    replay_logout_fenced(tracking, server, status, now_ms);
}

/// Takes a server's transport away for a logout.
///
/// Anyone waiting on a URL this connection was going to bring an answer for is
/// called off, because the answer was going to arrive over the transport that
/// is being taken away.
pub fn detach_transport_for_logout(server: &mut McpServer, waiters: &dyn LegacyUrlWaiters) -> ServerTransport {
    let transport = server.detach_transport();
    waiters.cancel_for_server(&server.config.name, server.connection_generation);
    transport
}

/// Why a server could not be logged out of.
#[derive(Debug, thiserror::Error)]
pub enum LogoutError {
    /// The server is a child process, so there is nothing to be logged out of.
    #[error("only remote MCP servers can be logged out of")]
    NotRemote,
    /// A logout of this server is already running.
    #[error("the authenticated identity changed while logging out")]
    AuthorityChanged,
    /// The credentials kept on this machine could not be removed.
    #[error(transparent)]
    Stored(#[from] StoreError),
}

/// Gives up a server's credentials, on this machine and at the issuer.
///
/// The order matters: nothing is revoked until the copy on this machine is
/// gone, because a credential revoked at the issuer and still on disk is one
/// The runtime would keep presenting and the server would keep refusing. If removing
/// the local copy fails, the server goes back to presenting exactly what it
/// was presenting before.
///
/// A logout that found nothing to remove and nothing on the server is not a
/// logout: it puts back what it took and reports that there was nothing there.
///
/// A server with no remote endpoint has nowhere to file stored credentials.
///
/// # Errors
///
/// Returns [`LogoutError`] when the server is a child process, when another
/// logout of it is already running, or when the credentials on this machine
/// could not be removed.
pub async fn logout_server(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'_>>,
    tracking: &mut LegacyUrlTracking<'_, '_>,
    lifecycle: &CredentialLifecycle<'_>,
    seams: PostSeams<'_>,
    status: RuntimeStatus,
    now_ms: i64,
) -> Result<LogoutResult, LogoutError> {
    let endpoint = server
        .config
        .remote_url()
        .map_err(|_| LogoutError::NotRemote)?
        .to_owned();
    let auth = detach_auth_for_logout(server).ok_or(LogoutError::AuthorityChanged)?;

    let removal = match lifecycle
        .store
        .delete(&server.config.name, &endpoint, lifecycle.cancel)
        .await
    {
        Ok(removal) => removal,
        Err(refusal) => {
            restore_auth_after_logout(tracking, server, auth, status, now_ms);
            return Err(refusal.into());
        }
    };
    if removal.removed == 0 && !auth.had_credentials() {
        restore_auth_after_logout(tracking, server, auth, status, now_ms);
        return Ok(LogoutResult::default());
    }

    advance_auth_generation(server, lifecycle.waiters);
    server.stop_subscription();
    *held = None;
    detach_transport_for_logout(server, lifecycle.waiters)
        .retire(Shutdown::Graceful, seams)
        .await;
    server.fail(LOGGED_OUT);
    server.connection.resolved_headers.clear();
    server.auth_credentials_stored = false;
    server.auth_logout_in_progress = false;

    let mut revocation_failed = false;
    let stored_elsewhere = removal
        .credentials
        .iter()
        .filter(|stored| auth.credentials() != Some(*stored));
    for credentials in auth.credentials().into_iter().chain(stored_elsewhere) {
        if let Err(refusal) = lifecycle.authorizer.revoke(credentials, lifecycle.cancel).await {
            revocation_failed |= !matches!(refusal, AuthorizationError::RevocationEndpointMissing);
        }
    }
    Ok(LogoutResult {
        removed: true,
        revocation_failed,
    })
}

#[cfg(test)]
mod tests;
