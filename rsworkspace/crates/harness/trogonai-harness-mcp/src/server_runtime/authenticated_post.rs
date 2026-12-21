//! One request to a remote server, made under whatever credential it takes.
//!
//! A server that refuses the credentials is not answering a question about the
//! request, it is answering a question about who is asking, so the refusal is
//! not passed back as a failure until there is nothing left to try. What the
//! refusal said is kept on the server, and depending on how the call is allowed
//! to renew credentials the request is either made again with what was just
//! granted, given back so the caller can decide, or turned into the standing
//! instruction that a person has to authorize this server.
//!
//! Only a caller whose authority reaches the whole runtime may renew anything
//! here: renewal is shared state, and a narrower caller that provoked a refusal
//! is told to get its own credential rather than being allowed to replace
//! everybody else's.

use trogonai_harness_host::Environment;

use crate::auth_challenge::{InvalidChallengeError, parse_challenge};
use crate::auth_effects::{AuthEffectAccess, AuthRejectionAction, AuthRetryPolicy, auth_rejection_action};
use crate::contract::{PrecommitGuard, TransportPrecommit};
use crate::feature_cache::Digest;
use crate::server_runtime::auth_challenge_capture::{mark_authentication_required, store_pending_challenge};
use crate::server_runtime::credential_lifecycle::authorizes_without_a_person;
use crate::server_runtime::credential_lifecycle::{
    CredentialError, CredentialLifecycle, authorize_for_challenge, resolved_headers_for_post,
};
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::server::McpServer;
use crate::streamable_http::{AuthRejection, PostError, PostOptions, PostResponse, PostSeams, now_ms, post};

/// Why an authenticated request produced no answer.
#[derive(Debug, thiserror::Error)]
pub enum AuthenticatedPostError {
    /// Working out or renewing the credential did not get there.
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// Credential resolution failed before any request in this operation was sent.
    #[error(transparent)]
    CredentialBeforeSend(CredentialError),
    /// The refusal named a challenge that does not parse.
    #[error(transparent)]
    Challenge(#[from] InvalidChallengeError),
    /// The request itself did not get an answer.
    #[error(transparent)]
    Post(#[from] PostError),
    /// The server went on refusing credentials that were renewed for it.
    #[error("the server kept refusing credentials that were renewed for it")]
    AuthenticationRetryLimit,
    /// The credential was renewed, so the request is the caller's to make again.
    #[error("the credential was renewed, so the request has to be made again")]
    AuthenticationUpdated,
}

/// Who the request may be made as, and how far it may go to stay allowed.
#[derive(Clone, Copy)]
pub struct PostAuthorization<'call> {
    /// What renewing a credential is done with.
    pub lifecycle: &'call CredentialLifecycle<'call>,
    /// The authority the call was admitted under.
    pub access: AuthEffectAccess<'call>,
    /// How many times a renewed credential may be tried again.
    pub retry_policy: AuthRetryPolicy,
    /// Where a configured variable is read from.
    pub environment: &'call dyn Environment,
}

impl std::fmt::Debug for PostAuthorization<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PostAuthorization")
            .field("access", &self.access)
            .field("retry_policy", &self.retry_policy)
            .finish_non_exhaustive()
    }
}

/// An answer, and the identity the request that got it went out under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedPost {
    /// What the server answered.
    pub response: PostResponse,
    /// The credential the answered request carried, as the cache partitions it.
    pub identity: Digest,
}

/// Sends one request, renewing the credential for as long as that is allowed.
///
/// # Errors
///
/// Returns [`AuthenticatedPostError`] when the credential cannot be worked out
/// or renewed, when the challenge a refusal named does not parse, when the
/// request itself fails, or when the refusal stands and the caller has to
/// either authorize the server or make the request again.
pub async fn authenticated_post<G>(
    server: &mut McpServer,
    seams: PostSeams<'_>,
    options: PostOptions<'_>,
    authorization: PostAuthorization<'_>,
    mut precommit: Option<&mut TransportPrecommit<G>>,
) -> Result<AuthenticatedPost, AuthenticatedPostError>
where
    G: PrecommitGuard,
    G::Error: std::fmt::Display,
{
    let PostAuthorization {
        lifecycle,
        access,
        retry_policy,
        environment,
    } = authorization;
    let mut authorization_attempts = 0_u8;
    let mut request_sent = false;
    loop {
        let resolved = resolved_headers_for_post(server, lifecycle, access, environment, now_ms(seams.clock))
            .await
            .map_err(|error| {
                if request_sent {
                    AuthenticatedPostError::Credential(error)
                } else {
                    AuthenticatedPostError::CredentialBeforeSend(error)
                }
            })?;
        let mut attempt = options;
        attempt.static_headers = &resolved.headers;
        request_sent = true;
        let response = post(seams, attempt, precommit.as_deref_mut()).await?;
        if response.auth_rejection == AuthRejection::None {
            return Ok(AuthenticatedPost {
                identity: auth_identity_for_headers(&resolved.headers),
                response,
            });
        }

        let challenge = match response.www_authenticate.as_deref() {
            Some(value) => parse_challenge(value)?,
            None => crate::auth_challenge::Challenge::default(),
        };
        if !access.permits_shared_effects() {
            access.authorize().await.map_err(CredentialError::from)?;
            return Err(CredentialError::AuthenticationRequired.into());
        }
        store_pending_challenge(server, challenge.clone(), lifecycle.waiters)
            .map_err(|_| CredentialError::AuthorityChanged)?;
        let endpoint = server
            .config
            .remote_url()
            .map_err(|_| CredentialError::NotRemote)?
            .to_owned();
        match auth_rejection_action(
            authorizes_without_a_person(server, &endpoint, environment),
            retry_policy,
            authorization_attempts,
        ) {
            AuthRejectionAction::RequireInteractive => {
                mark_authentication_required(server);
                return Err(CredentialError::AuthenticationRequired.into());
            }
            AuthRejectionAction::RetryLimit => {
                return Err(AuthenticatedPostError::AuthenticationRetryLimit);
            }
            AuthRejectionAction::AuthorizeWithoutRetry => {
                authorize_for_challenge(server, &challenge, lifecycle, environment).await?;
                return Err(AuthenticatedPostError::AuthenticationUpdated);
            }
            AuthRejectionAction::AuthorizeAndRetry => {
                authorization_attempts = authorization_attempts.saturating_add(1);
                authorize_for_challenge(server, &challenge, lifecycle, environment).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests;
