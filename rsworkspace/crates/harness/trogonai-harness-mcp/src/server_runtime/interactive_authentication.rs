//! Authenticating against a server with a person in the loop.
//!
//! Everything else that gets credentials for a server does it without anybody
//! watching: a refusal arrives, the exchange runs, and what comes back is put
//! on. This one is the case where a person is sent to their browser, which
//! means the slow part takes as long as they take. In that time the same server
//! can be logged out of, authenticated again by somebody else, or the runtime
//! can be shutting down, so what was true before they were asked is written
//! down and checked again before anything is published.
//!
//! Publishing is where it becomes real: the credentials are written to the
//! store, put onto the server, and the standing refusal that started all of
//! this is cleared. Only then is the server allowed to be ready again, and only
//! when its catalog is one anybody may be served. A catalog that belonged to
//! whoever was authenticated before is not made public by somebody else
//! authenticating.
//!
//! An environment variable that is set but empty is treated as one that was not
//! set, as everywhere else a client secret is read.

use std::collections::HashSet;

use trogonai_harness_host::{LoopbackOpener, UrlOpener};
use trogonai_harness_types::Credential;

use crate::auth::AuthenticationResult;
use crate::authorization::{AuthorizationError, AuthorizationOptions};
use crate::credential_store::StoreError;
use crate::credentials::{AuthorizationResult, ClientConfig};
use crate::feature_cache::CacheScope;
use crate::server_runtime::catalog_identity::server_catalog_available;
use crate::server_runtime::connect::ServerConnect;
use crate::server_runtime::connection::check_connection_control;
use crate::server_runtime::credential_lifecycle::install_credentials;
use crate::server_runtime::logout::{PublicationRefusedError, validate_interactive_auth_publication};
use crate::server_runtime::server::McpServer;
use crate::server_runtime::subscription_recovery::{RecoveryError, resume_tool_subscription_after_authentication};
use crate::stdio::elapsed_millis_since_start;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

/// Why authenticating against a server did not settle it.
#[derive(Debug, thiserror::Error)]
pub enum AuthenticateError {
    /// The server is not one that is reached over the network.
    #[error("the server has no remote endpoint to authenticate against")]
    NotRemote,
    /// The configuration names an environment variable that holds no secret.
    #[error("the environment does not hold a client secret in {0}")]
    ClientSecretMissing(String),
    /// What was granted may not be published.
    #[error(transparent)]
    Publication(#[from] PublicationRefusedError),
    /// The exchange with the issuer failed.
    #[error(transparent)]
    Authorization(#[from] AuthorizationError),
    /// What was granted could not be written down.
    #[error(transparent)]
    Stored(#[from] StoreError),
    /// The change subscription could not be opened again afterwards.
    #[error(transparent)]
    Resumed(#[from] Box<RecoveryError>),
}

impl From<RecoveryError> for AuthenticateError {
    fn from(error: RecoveryError) -> Self {
        Self::Resumed(Box::new(error))
    }
}

/// What sending a person to their browser needs from outside the server.
///
/// It is named here instead, because it is the one thing about the runtime this call reads and
/// a server that knows nothing about what owns it is the easier thing to test.
pub struct InteractiveAuthentication<'call> {
    /// Sends the person to the authorization server.
    pub opener: &'call dyn UrlOpener,
    /// Opens the socket the grant comes back to.
    pub loopback: &'call dyn LoopbackOpener,
    /// Whether the runtime is shutting down, in which case nothing is published.
    pub retiring: bool,
}

impl std::fmt::Debug for InteractiveAuthentication<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InteractiveAuthentication")
            .field("retiring", &self.retiring)
            .finish_non_exhaustive()
    }
}

/// Gets credentials for `server` with the caller's give-up flag checked first.
///
/// # Errors
///
/// Same as [`authenticate_server`], except cancellation on the way in is
/// reported as [`AuthenticateError::Publication`].
pub async fn authenticate_server_controlled<'reader>(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    asking: InteractiveAuthentication<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<AuthenticationResult, AuthenticateError> {
    check_connection_control(
        &connect.control,
        i64::try_from(elapsed_millis_since_start(connect.seams.clock)).unwrap_or(i64::MAX),
    )
    .map_err(|_| AuthenticateError::Publication(PublicationRefusedError::AuthorityChanged))?;
    authenticate_server(server, held, claimed, connect, asking, reader).await
}

/// Gets credentials for `server` by asking a person, and puts them on.
///
/// Returns [`AuthenticationResult::IssuerMismatch`] rather than an error when
/// the authorization server answered under a name nobody asked for, because
/// both names are what a person needs in order to judge whether to trust it.
///
/// The change subscription is opened again at the end, because a subscription
/// that ended by being refused ended for the reason that has just been settled.
///
/// # Errors
///
/// [`AuthenticateError::NotRemote`] when the configuration names no endpoint,
/// [`AuthenticateError::ClientSecretMissing`] when it names an environment
/// variable holding nothing, [`AuthenticateError::Publication`] when the
/// runtime is retiring or the authenticated identity moved on while the person
/// was being asked, and otherwise whatever the exchange, the store, or
/// reopening the subscription refused.
pub async fn authenticate_server<'reader>(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    asking: InteractiveAuthentication<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<AuthenticationResult, AuthenticateError> {
    let endpoint = server
        .config
        .remote_url()
        .map_err(|_| AuthenticateError::NotRemote)?
        .to_owned();
    let auth = server.config.auth.clone().unwrap_or_default();
    let client_secret = match auth.client_secret_env.as_deref() {
        Some(name) => Some(
            connect
                .environment
                .var(name)
                .as_deref()
                .and_then(|value| Credential::new(value).ok())
                .ok_or_else(|| AuthenticateError::ClientSecretMissing(name.to_owned()))?,
        ),
        None => None,
    };
    if server.auth_logout_in_progress {
        return Err(PublicationRefusedError::AuthorityChanged.into());
    }
    let generation = server.auth_generation;
    let challenge = server.pending_auth_challenge.clone().unwrap_or_default();
    let previous_scope = server
        .auth_credentials
        .as_ref()
        .map(|credentials| credentials.scope.clone());

    let config = ClientConfig {
        resource: auth.resource,
        issuer: auth.issuer,
        client_id: auth.client_id,
        client_secret,
        client_metadata_url: auth.client_metadata_url,
        scopes: auth.scopes,
        callback_port: auth.callback_port,
    };
    let granted = connect
        .lifecycle
        .authorizer
        .authorize_interactive(
            &AuthorizationOptions {
                endpoint: &endpoint,
                challenge: &challenge,
                config: &config,
                previous_scope: previous_scope.as_deref(),
            },
            asking.opener,
            asking.loopback,
            connect.lifecycle.cancel,
        )
        .await?;
    let credentials = match granted {
        AuthorizationResult::Credentials(credentials) => *credentials,
        AuthorizationResult::IssuerMismatch(mismatch) => {
            return Ok(AuthenticationResult::IssuerMismatch(mismatch));
        }
    };

    if connect.control.cancellation().state().cancelled() {
        return Err(PublicationRefusedError::AuthorityChanged.into());
    }
    validate_interactive_auth_publication(server, generation, asking.retiring)?;
    let _ = connect
        .lifecycle
        .store
        .save(&server.config.name, &credentials, connect.lifecycle.cancel)
        .await?;
    install_credentials(server, credentials, connect.lifecycle.waiters);
    server.auth_credentials_stored = true;
    server.pending_auth_challenge = None;

    if server_catalog_available(server)
        && server
            .connection
            .tool_catalog
            .metadata
            .is_some_and(|metadata| metadata.scope == CacheScope::Public)
    {
        server.ready(elapsed_millis_since_start(connect.seams.clock));
    }

    resume_tool_subscription_after_authentication(server, held, claimed, connect, reader).await?;
    Ok(AuthenticationResult::Authenticated)
}

#[cfg(test)]
mod tests;
