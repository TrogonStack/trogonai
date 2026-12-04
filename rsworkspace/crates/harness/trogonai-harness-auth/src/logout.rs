//! Signing out of a session, here and at the issuer.

use trogonai_harness_host::CancelToken;

use crate::oauth::{TokenTypeHint, discover, revoke_token};
use crate::session::{Session, validate_e2e_endpoint};
use crate::session_store::{DeleteOutcome, SessionStore, StoreError};
use crate::teams::LogoutResult;
use crate::transport::OAuthTransport;

/// Signing out could not remove the stored session.
///
/// The one failure a person has to be told about as a failure: the session file
/// is still there, so the runtime is still signed in and saying otherwise would be a lie.
#[derive(Debug, thiserror::Error)]
#[error("the stored session could not be removed: {source}")]
pub struct SessionNotDeletedError {
    /// What went wrong taking the lock or removing the file.
    #[source]
    pub source: StoreError,
}

/// Signs out: removes the stored session and revokes what it held.
///
/// A machine with no session file signs out successfully and does nothing,
/// which is what makes signing out twice safe.
///
/// The remote revocation is skipped when the removal is not durable, because a
/// session that may come back after a crash must not have had its tokens
/// revoked underneath it. It is reported as failed in that case for the same
/// reason it is reported as failed when the session could not be read: the
/// tokens are still live somewhere and nobody asked the issuer to stop them.
///
/// # Errors
///
/// [`SessionNotDeletedError`] when the session file is still there afterwards.
pub async fn logout(
    sessions: &SessionStore,
    transport: &dyn OAuthTransport,
    cancel: &CancelToken,
) -> Result<LogoutResult, SessionNotDeletedError> {
    let mutation = sessions
        .begin_existing(cancel)
        .await
        .map_err(|source| SessionNotDeletedError { source })?;
    let Some(mutation) = mutation else {
        return Ok(LogoutResult::default());
    };

    let loaded = mutation.load().await;
    let session = loaded.as_ref().ok().and_then(Option::as_ref);
    let session_unreadable = loaded.is_err();

    let removal = mutation
        .delete()
        .await
        .map_err(|source| SessionNotDeletedError { source })?;

    let local_durability_failed = removal == DeleteOutcome::DeletedNotDurable;
    let mut remote_revocation_failed = session_unreadable || local_durability_failed;
    if !local_durability_failed
        && let Some(session) = session
        && revoke_session(transport, session).await.is_err()
    {
        remote_revocation_failed = true;
    }

    Ok(LogoutResult {
        session_deleted: removal != DeleteOutcome::Missing,
        local_durability_failed,
        remote_revocation_failed,
    })
}

/// Why the issuer was not told to stop accepting a session's tokens.
#[derive(Debug)]
enum NotRevoked {
    /// The issuer offers no revocation endpoint at all.
    NoEndpoint,
    /// The endpoint the issuer named pointed off a loopback issuer.
    Endpoint,
    /// The request to the endpoint did not succeed.
    Request,
}

/// Asks the issuer to stop accepting both of a session's tokens.
///
/// Both requests are sent before either answer is looked at, because an issuer
/// that refuses the refresh token is still worth asking about the access token:
/// leaving one live is the failure this is here to avoid.
async fn revoke_session(transport: &dyn OAuthTransport, session: &Session) -> Result<(), NotRevoked> {
    let metadata = discover(transport, &session.issuer)
        .await
        .map_err(|_| NotRevoked::Request)?;
    let endpoint = metadata.revocation_endpoint.ok_or(NotRevoked::NoEndpoint)?;
    validate_e2e_endpoint(&session.issuer, &endpoint).map_err(|_| NotRevoked::Endpoint)?;

    let refresh = revoke_token(
        transport,
        &endpoint,
        &session.client_id,
        &session.refresh_token,
        TokenTypeHint::RefreshToken,
    )
    .await;
    let access = revoke_token(
        transport,
        &endpoint,
        &session.client_id,
        &session.access_token,
        TokenTypeHint::AccessToken,
    )
    .await;
    refresh.map_err(|_| NotRevoked::Request)?;
    access.map_err(|_| NotRevoked::Request)?;
    Ok(())
}

#[cfg(test)]
mod tests;
