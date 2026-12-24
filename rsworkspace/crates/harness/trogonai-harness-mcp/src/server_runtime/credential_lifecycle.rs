//! Getting and keeping the credentials a remote server is reached with.
//!
//! A credential goes stale on a clock nobody controls, and a server that
//! refuses says what would have been accepted. Both of those turn into the
//! same three steps: work out what is needed, ask the issuer for it, and put
//! what came back onto the server. The asking is the slow part, and the server
//! can change underneath it, so what was true before the ask is written down
//! and checked again after it. If the identity moved on in between, the answer
//! is an answer to a question nobody is asking any more and is dropped rather
//! than installed.
//!
//! Dropping it is not a failure. Whoever advanced the generation did so
//! because they wanted these credentials gone, and handing them a fresh copy
//! of what they just discarded would undo that.
//!
//! An environment variable that is set but empty is treated as one that was
//! not set: a client secret is a secret, and an empty one is nothing to
//! present.

use std::time::Duration;

use trogonai_harness_host::private_state::LockError;

use trogonai_harness_host::{CancelToken, Clock, Environment};
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::Credential;

use crate::auth_challenge::Challenge;
use crate::auth_effects::{AuthEffectAccess, automated_authorization_enabled};
use crate::authorization::{AuthorizationError, AuthorizationOptions, Authorizer, RefreshControl};
use crate::contract::{McpTransport, ServerConfig};
use crate::credential_store::{CredentialQuery, CredentialSnapshot, CredentialStore, RefreshPublication, StoreError};
use crate::credentials::{AuthorizationResult, ClientConfig, Credentials};
use crate::feature_cache::Digest;
use crate::operation_control::OperationHaltedError;
use crate::server_runtime::access_guard::AccessError;
use crate::server_runtime::auth_challenge_capture::advance_auth_generation;
use crate::server_runtime::connection::{ConnectionControl, check_connection_control};
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::resolved_headers::{HeaderResolutionError, ResolvedHeaderSet, build_resolved_headers};
use crate::server_runtime::server::{CredentialStanding, LegacyUrlWaiters, McpServer};
use crate::stdio::elapsed_millis;

mod constants;
pub(crate) use constants::LOGGED_OUT;
use constants::SERVER_NAME_ECHO_LIMIT;

/// Why a server's credentials stopped working, as a person is told it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CredentialLoss {
    /// The credential ran out and cannot be renewed.
    Expired,
    /// The issuer would not renew the credential.
    RefreshFailed,
}

impl CredentialLoss {
    fn message(self, server_name: &str) -> String {
        let reason = match self {
            Self::Expired => "MCP credentials expired.",
            Self::RefreshFailed => "MCP credential refresh failed.",
        };
        format!(
            "{reason} Run /mcp auth {} --open.",
            TerminalSafe::encode(server_name.as_bytes(), SERVER_NAME_ECHO_LIMIT).into_string()
        )
    }
}

/// Why credentials could not be got or kept.
#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    /// The credential is gone and there is no way to renew it without a person.
    #[error("the server needs credentials that only a person can grant")]
    AuthenticationRequired,
    /// The credentials are being given up while this was being decided.
    #[error("the authenticated identity is being given up")]
    AuthorityChanged,
    /// The configuration names an environment variable that holds no secret.
    #[error("the environment does not hold a client secret in {0}")]
    ClientSecretMissing(String),
    /// The server is not one that is reached over the network.
    #[error("the server has no remote endpoint to authenticate against")]
    NotRemote,
    /// The authorization server was not the one that was asked for.
    #[error("the authorization server was not the one that was asked for")]
    IssuerMismatch,
    /// The exchange with the issuer failed.
    #[error(transparent)]
    Authorization(#[from] AuthorizationError),
    /// What was granted could not be written down.
    #[error(transparent)]
    Stored(#[from] StoreError),
    /// The attempt this was part of was given up on or ran out of time.
    #[error(transparent)]
    Halted(#[from] OperationHaltedError),
    /// The authority the call was admitted under no longer reaches the server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The headers to reach the server with could not be worked out.
    #[error(transparent)]
    Headers(#[from] HeaderResolutionError),
}

/// Everything the credential steps reach outside the server itself.
///
/// None of them is ever wanted one at a time, so they travel together and the server stays
/// something that knows nothing about what owns it.
pub struct CredentialLifecycle<'run> {
    /// Who talks to the issuer.
    pub authorizer: &'run Authorizer,
    /// Where a granted credential is kept.
    pub store: &'run CredentialStore,
    /// Who is told that everything granted under the old identity is void.
    pub waiters: &'run dyn LegacyUrlWaiters,
    /// The token whose cancellation ends the exchange.
    pub cancel: &'run CancelToken,
    /// How long the exchange has to finish.
    pub budget: Duration,
}

impl std::fmt::Debug for CredentialLifecycle<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialLifecycle")
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

/// The stored credentials, read the first time a server asks and kept for the
/// servers that ask after it.
///
/// A pass over many servers would otherwise read the whole store once per
/// server. A read that failed is not kept, so the next server asks again.
#[derive(Debug, Default)]
pub struct StoredCredentialsSlot {
    snapshot: Option<CredentialSnapshot>,
}

impl StoredCredentialsSlot {
    async fn get(&mut self, lifecycle: &CredentialLifecycle<'_>) -> Result<&CredentialSnapshot, StoreError> {
        let snapshot = match self.snapshot.take() {
            Some(snapshot) => snapshot,
            None => lifecycle.store.snapshot(lifecycle.cancel).await?,
        };
        Ok(self.snapshot.insert(snapshot))
    }
}

/// Puts a server's stored credentials onto it before it is first reached.
///
/// Only a server reached over the network, configured to use what was kept for
/// it, and not already holding credentials has anything to load. Credentials in
/// hand are the ones in use, and reading over them would undo whatever put them
/// there.
///
/// The bounds are checked on both sides of the read. Reading goes to a store
/// the process does not own and can take a while, and credentials put onto a
/// server whose attempt was abandoned in the meantime are credentials nobody
/// asked for.
///
/// Nothing is retired here, because a server with nothing in hand granted
/// nothing that could still be outstanding.
///
/// Returns whether stored credentials were found and installed.
///
/// # Errors
///
/// [`CredentialError::NotRemote`] when the configuration names no endpoint to
/// have kept credentials for, [`CredentialError::Halted`] when the attempt was
/// given up on or ran out of time, and [`CredentialError::Stored`] when the
/// store could not be read.
pub async fn load_stored_credentials(
    server: &mut McpServer,
    control: &ConnectionControl<'_>,
    clock: &dyn Clock,
    lifecycle: &CredentialLifecycle<'_>,
) -> Result<bool, CredentialError> {
    load_stored_credentials_from(server, control, clock, lifecycle, &mut StoredCredentialsSlot::default()).await
}

/// As [`load_stored_credentials`], reading the store through `slot` so that
/// servers sharing one slot share one read.
///
/// # Errors
///
/// As [`load_stored_credentials`].
pub async fn load_stored_credentials_from(
    server: &mut McpServer,
    control: &ConnectionControl<'_>,
    clock: &dyn Clock,
    lifecycle: &CredentialLifecycle<'_>,
    slot: &mut StoredCredentialsSlot,
) -> Result<bool, CredentialError> {
    check_connection_control(control, elapsed_millis(clock))?;
    if server.config.transport == McpTransport::Stdio
        || !server.config.allow_stored_credentials
        || server.auth_credentials.is_some()
    {
        return Ok(false);
    }

    let endpoint = server
        .config
        .remote_url()
        .map_err(|_| CredentialError::NotRemote)?
        .to_owned();
    let auth = server.config.auth.clone().unwrap_or_default();
    let stored = slot
        .get(lifecycle)
        .await?
        .find(CredentialQuery {
            server_identity: &server.config.name,
            endpoint: &endpoint,
            resource: auth.resource.as_deref(),
            issuer: auth.issuer.as_deref(),
        })
        .map_err(StoreError::from)?;

    check_connection_control(control, elapsed_millis(clock))?;
    let Some(credentials) = stored else {
        return Ok(false);
    };
    server.auth_credentials = Some(credentials);
    server.auth_credentials_stored = true;
    server.credential_standing = CredentialStanding::Usable;
    Ok(true)
}

/// Puts freshly granted credentials onto a server, retiring what it held.
///
/// Advancing the generation first is what makes everything granted under the
/// old credentials stop belonging to anybody, including the calls waiting on a
/// URL that was opened under them. Usable credentials answer whatever refusal
/// was still standing, so it is dropped with them.
pub fn install_credentials(server: &mut McpServer, credentials: Credentials, waiters: &dyn LegacyUrlWaiters) {
    advance_auth_generation(server, waiters);
    server.auth_credentials = Some(credentials);
    server.credential_standing = CredentialStanding::Usable;
    server.pending_auth_challenge = None;
}

/// Records that the credentials a server holds can only be replaced by a
/// person.
///
/// The dead credentials stay in hand so the next authorization can offer their
/// scope, but they stop counting and the server reads as needing
/// authentication everywhere it is shown. A generation that moved since the
/// refusal was asked for means newer credentials already landed, and those are
/// not the ones that were refused.
pub fn mark_reauthentication_required(
    server: &mut McpServer,
    expected_generation: u64,
    waiters: &dyn LegacyUrlWaiters,
) {
    if server.auth_generation != expected_generation {
        return;
    }
    advance_auth_generation(server, waiters);
    server.credential_standing = CredentialStanding::Rejected;
    if server.pending_auth_challenge.is_none() {
        server.pending_auth_challenge = Some(Challenge::default());
    }
}

fn stored_query<'a>(server_name: &'a str, held: &'a Credentials) -> CredentialQuery<'a> {
    CredentialQuery {
        server_identity: server_name,
        endpoint: &held.endpoint,
        resource: Some(&held.resource),
        issuer: Some(&held.issuer),
    }
}

/// Gives up a login another terminal logged out of, so renewing it does not
/// save it back.
fn end_login_signed_out_elsewhere(server: &mut McpServer, expected_generation: u64, waiters: &dyn LegacyUrlWaiters) {
    mark_reauthentication_required(server, expected_generation, waiters);
    server.auth_credentials = None;
    server.auth_credentials_stored = false;
    server.fail(LOGGED_OUT);
}

/// Renews a server's credential when it is close enough to expiry to matter.
///
/// Returns whether anything was renewed. Nothing to renew, nothing worth
/// renewing yet, and an identity that moved on while the issuer was answering
/// all come back as `false`, because in each of them the server is left holding
/// exactly what it was holding.
///
/// The store is read first, because other terminals share it. A login another
/// terminal saved in the meantime is taken instead of renewing the one held,
/// and a login another terminal removed is given up rather than renewed and
/// saved back, which would undo that logout.
///
/// A credential that cannot be renewed leaves the server failed with a message
/// naming the command that fixes it, because nothing else is going to tell the
/// person that their access ran out. A cancelled or timed-out exchange does
/// not, because it says nothing about whether the credential was any good.
///
/// # Errors
///
/// [`CredentialError::AuthenticationRequired`] for a credential that carries no
/// refresh token, and otherwise whatever the exchange or the store refused.
pub async fn refresh_shared_credentials(
    server: &mut McpServer,
    lifecycle: &CredentialLifecycle<'_>,
    now_ms: i64,
) -> Result<bool, CredentialError> {
    if server.auth_logout_in_progress {
        return Ok(false);
    }
    let Some(current) = server.auth_credentials.as_ref() else {
        return Ok(false);
    };
    if !current.needs_refresh(now_ms) {
        return Ok(false);
    }
    if lifecycle.cancel.is_cancelled() {
        return Err(AuthorizationError::Cancelled.into());
    }
    let mut source = current.clone();
    let started = lifecycle.store.elapsed();
    let observed = lifecycle
        .store
        .refresh_snapshot(stored_query(&server.config.name, &source), lifecycle.cancel)
        .await?;
    let _coordination = lifecycle
        .store
        .coordinate_refresh(
            &server.config.name,
            &source,
            lifecycle
                .budget
                .saturating_sub(lifecycle.store.elapsed().saturating_sub(started)),
            lifecycle.cancel,
        )
        .await
        .map_err(|error| match error {
            StoreError::Locked(LockError::Cancelled) => CredentialError::Authorization(AuthorizationError::Cancelled),
            StoreError::Locked(LockError::Busy) => CredentialError::Authorization(AuthorizationError::TimedOut),
            error => CredentialError::Stored(error),
        })?;
    loop {
        if lifecycle.cancel.is_cancelled() {
            return Err(AuthorizationError::Cancelled.into());
        }
        if lifecycle.store.elapsed().saturating_sub(started) >= lifecycle.budget {
            return Err(AuthorizationError::TimedOut.into());
        }
        let expected = lifecycle
            .store
            .refresh_snapshot(stored_query(&server.config.name, &source), lifecycle.cancel)
            .await?;
        if expected.credentials.is_none() && expected.logout_since(&observed) {
            end_login_signed_out_elsewhere(server, server.auth_generation, lifecycle.waiters);
            return Err(CredentialError::AuthenticationRequired);
        }
        match expected.credentials.as_ref() {
            Some(stored) if *stored != source => {
                install_credentials(server, stored.clone(), lifecycle.waiters);
                server.auth_credentials_stored = true;
                if !stored.needs_refresh(now_ms) {
                    return Ok(true);
                }
                source = stored.clone();
            }
            None if server.auth_credentials_stored => {
                end_login_signed_out_elsewhere(server, server.auth_generation, lifecycle.waiters);
                return Err(CredentialError::AuthenticationRequired);
            }
            _ => {}
        }
        let generation = server.auth_generation;
        if source.refresh_token.is_none() && server.config.uses_workload_grant() {
            // Nothing to renew with, and nothing needs renewing: the server
            // refuses the stale token and that refusal is answered with a
            // fresh grant, without a person.
            return Ok(false);
        }
        if source.refresh_token.is_none() {
            server.fail(&CredentialLoss::Expired.message(&server.config.name));
            mark_reauthentication_required(server, generation, lifecycle.waiters);
            return Err(CredentialError::AuthenticationRequired);
        }

        let control = RefreshControl {
            budget: lifecycle
                .budget
                .saturating_sub(lifecycle.store.elapsed().saturating_sub(started)),
            cancel: lifecycle.cancel,
        };
        let refreshed = match lifecycle.authorizer.refresh(&source, &control).await {
            Ok(refreshed) => refreshed,
            Err(error @ (AuthorizationError::Cancelled | AuthorizationError::TimedOut)) => {
                return Err(error.into());
            }
            Err(AuthorizationError::RefreshRejected) => {
                let current = lifecycle
                    .store
                    .refresh_snapshot(stored_query(&server.config.name, &source), lifecycle.cancel)
                    .await?;
                if current != expected {
                    if let Some(ref credentials) = current.credentials
                        && credentials.needs_refresh(now_ms)
                    {
                        install_credentials(server, credentials.clone(), lifecycle.waiters);
                        server.auth_credentials_stored = true;
                        source = credentials.clone();
                        continue;
                    }
                    return adopt_concurrent_login(server, current.credentials, lifecycle);
                }
                server.fail(&CredentialLoss::RefreshFailed.message(&server.config.name));
                mark_reauthentication_required(server, generation, lifecycle.waiters);
                return Err(CredentialError::AuthenticationRequired);
            }
            Err(error) => {
                server.fail(&CredentialLoss::RefreshFailed.message(&server.config.name));
                return Err(error.into());
            }
        };
        if server.auth_logout_in_progress || server.auth_generation != generation {
            return Ok(false);
        }
        match lifecycle
            .store
            .publish_refresh(
                stored_query(&server.config.name, &source),
                &expected,
                &refreshed,
                lifecycle.cancel,
            )
            .await?
        {
            RefreshPublication::Published => {}
            RefreshPublication::Changed(current) => {
                let current = current.map(|credentials| *credentials);
                if let Some(ref credentials) = current
                    && credentials.needs_refresh(now_ms)
                {
                    install_credentials(server, credentials.clone(), lifecycle.waiters);
                    server.auth_credentials_stored = true;
                    source = credentials.clone();
                    continue;
                }
                return adopt_concurrent_login(server, current, lifecycle);
            }
        }
        install_credentials(server, refreshed, lifecycle.waiters);
        server.auth_credentials_stored = true;
        return Ok(true);
    }
}

fn adopt_concurrent_login(
    server: &mut McpServer,
    current: Option<Credentials>,
    lifecycle: &CredentialLifecycle<'_>,
) -> Result<bool, CredentialError> {
    match current {
        Some(credentials) => {
            install_credentials(server, credentials, lifecycle.waiters);
            server.auth_credentials_stored = true;
            Ok(true)
        }
        None => {
            end_login_signed_out_elsewhere(server, server.auth_generation, lifecycle.waiters);
            Err(CredentialError::AuthenticationRequired)
        }
    }
}

/// Authorizes against what a server's refusal said it would have accepted.
///
/// The scope a credential already held is offered to the issuer, so a server
/// that refused for insufficient scope is asked for the old scope widened
/// rather than for the new scope alone.
///
/// # Errors
///
/// [`CredentialError::AuthorityChanged`] when the credentials are being given
/// up, [`CredentialError::ClientSecretMissing`] when the configuration names an
/// environment variable that holds nothing, [`CredentialError::IssuerMismatch`]
/// when the authorization server is not the one that was asked for, and
/// otherwise whatever the exchange or the store refused.
pub async fn authorize_for_challenge(
    server: &mut McpServer,
    challenge: &Challenge,
    lifecycle: &CredentialLifecycle<'_>,
    environment: &dyn Environment,
) -> Result<(), CredentialError> {
    let endpoint = server
        .config
        .remote_url()
        .map_err(|_| CredentialError::NotRemote)?
        .to_owned();
    let auth = server.config.auth.clone().unwrap_or_default();
    let client_secret = match auth.client_secret_env.as_deref() {
        Some(name) => Some(
            environment
                .var(name)
                .as_deref()
                .and_then(|value| Credential::new(value).ok())
                .ok_or_else(|| CredentialError::ClientSecretMissing(name.to_owned()))?,
        ),
        None => None,
    };
    if server.auth_logout_in_progress {
        return Err(CredentialError::AuthorityChanged);
    }
    let generation = server.auth_generation;
    let previous_scope = server
        .auth_credentials
        .as_ref()
        .map(|credentials| credentials.scope.clone());

    let source = credential_source(&server.config, &endpoint, environment);
    let config = ClientConfig {
        resource: auth.resource,
        issuer: auth.issuer,
        client_id: auth.client_id,
        client_secret,
        client_metadata_url: auth.client_metadata_url,
        scopes: auth.scopes,
        callback_port: auth.callback_port,
    };
    let options = AuthorizationOptions {
        endpoint: &endpoint,
        challenge,
        config: &config,
        previous_scope: previous_scope.as_deref(),
    };
    let granted = match source {
        CredentialSource::WorkloadGrant { command } => {
            lifecycle
                .authorizer
                .authorize_workload(&options, command, lifecycle.cancel)
                .await?
        }
        CredentialSource::Browser | CredentialSource::Automated => {
            lifecycle
                .authorizer
                .authorize_automated(&options, lifecycle.cancel)
                .await?
        }
    };
    let credentials = match granted {
        AuthorizationResult::Credentials(credentials) => *credentials,
        AuthorizationResult::IssuerMismatch(_) => return Err(CredentialError::IssuerMismatch),
    };
    if server.auth_logout_in_progress || server.auth_generation != generation {
        return Ok(());
    }
    lifecycle
        .store
        .save(&server.config.name, &credentials, lifecycle.cancel)
        .await
        .map(|_| ())?;
    install_credentials(server, credentials, lifecycle.waiters);
    server.auth_credentials_stored = true;
    Ok(())
}

/// Answers a server's standing refusal, when this endpoint may be answered
/// without a person.
///
/// Returns whether an exchange was attempted. Only an endpoint on this machine
/// with the automation switch set is answered this way; everything else waits
/// for somebody to run the command.
///
/// A server that refused without saying anything readable is still authorized
/// against, with an empty challenge: the refusal happened, and what
/// authenticating needs is then discovered rather than read off the header.
///
/// # Errors
///
/// [`CredentialError::AuthorityChanged`] when the credentials are being given
/// up, and otherwise whatever [`authorize_for_challenge`] refused.
pub async fn authorize_pending_challenge_if_automated(
    server: &mut McpServer,
    lifecycle: &CredentialLifecycle<'_>,
    environment: &dyn Environment,
) -> Result<bool, CredentialError> {
    let endpoint = server.config.remote_url().map_err(|_| CredentialError::NotRemote)?;
    if !authorizes_without_a_person(server, endpoint, environment) {
        return Ok(false);
    }
    if server.auth_logout_in_progress {
        return Err(CredentialError::AuthorityChanged);
    }
    let challenge = server.pending_auth_challenge.clone().unwrap_or_default();
    authorize_for_challenge(server, &challenge, lifecycle, environment).await?;
    Ok(true)
}

/// How a server's refusal is answered with new credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialSource<'config> {
    /// A person signs in through the browser, with `/mcp auth`.
    Browser,
    /// The runtime follows the browser flow itself, which only an endpoint on
    /// this machine with the automation switch set allows.
    Automated,
    /// A workload authorization grant printed by `command`, which needs no
    /// person.
    WorkloadGrant {
        /// The program, with its arguments, that prints the grant.
        command: &'config [String],
    },
}

/// How `config`'s refusals are answered, reaching it at `endpoint`.
///
/// A configured grant command wins over the automation switch: it says how
/// the server is meant to be reached, while the switch only lets tests stand
/// in for a person.
#[must_use]
pub fn credential_source<'config>(
    config: &'config ServerConfig,
    endpoint: &str,
    environment: &dyn Environment,
) -> CredentialSource<'config> {
    match config.auth.as_ref() {
        Some(auth) if auth.uses_workload_grant() => CredentialSource::WorkloadGrant {
            command: &auth.workload_grant_command,
        },
        _ if automated_authorization_enabled(endpoint, environment) => CredentialSource::Automated,
        _ => CredentialSource::Browser,
    }
}

/// Whether a refusal from `server` may be answered without a person.
#[must_use]
pub fn authorizes_without_a_person(server: &McpServer, endpoint: &str, environment: &dyn Environment) -> bool {
    credential_source(&server.config, endpoint, environment) != CredentialSource::Browser
}

/// Works out the headers a request to `server` goes out with, having first
/// made sure the credential among them is one the server will still accept.
///
/// Who the caller is decides what may be done about a credential that is close
/// to running out. A caller holding the whole runtime's authority renews it,
/// because the renewed credential is what every other caller will find next. A
/// narrower caller may not: its authority is over what this call does, not over
/// what the next one is handed, so it is told to get credentials of its own
/// rather than having the shared ones replaced underneath everybody.
///
/// The authority is checked again in the moment before that refusal. It was
/// checked once already, and asking twice costs nothing next to reporting that
/// credentials are needed to a caller that had already lost the right to reach
/// the server at all.
///
/// Nothing waits here, because holding the server is what the borrow already says.
///
/// # Errors
///
/// [`CredentialError::Access`] when the authority no longer reaches the
/// server, [`CredentialError::AuthenticationRequired`] when a narrower caller
/// holds a credential that has to be renewed, [`CredentialError::Headers`]
/// when the headers could not be worked out, and otherwise whatever renewing
/// the credential refused.
pub async fn resolved_headers_for_post(
    server: &mut McpServer,
    lifecycle: &CredentialLifecycle<'_>,
    access: AuthEffectAccess<'_>,
    environment: &dyn Environment,
    now_ms: i64,
) -> Result<ResolvedHeaderSet, CredentialError> {
    if access.permits_shared_effects() {
        refresh_shared_credentials(server, lifecycle, now_ms).await?;
    } else {
        access.authorize().await?;
        if let Some(held) = server.auth_credentials.as_ref()
            && held.needs_refresh(now_ms)
        {
            access.authorize().await?;
            return Err(CredentialError::AuthenticationRequired);
        }
    }
    Ok(build_resolved_headers(server, environment)?)
}

/// Which cached answers this caller reaching this server right now is entitled
/// to.
///
/// The identity is taken from the headers the request would actually go out
/// with, which is what makes a renewed credential land in a different
/// partition from the one it replaced.
///
/// # Errors
///
/// Returns whatever [`resolved_headers_for_post`] refused.
pub async fn current_auth_identity_for_access(
    server: &mut McpServer,
    lifecycle: &CredentialLifecycle<'_>,
    access: AuthEffectAccess<'_>,
    environment: &dyn Environment,
    now_ms: i64,
) -> Result<Digest, CredentialError> {
    let resolved = resolved_headers_for_post(server, lifecycle, access, environment, now_ms).await?;
    Ok(auth_identity_for_headers(&resolved.headers))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod shared_refresh_tests;
