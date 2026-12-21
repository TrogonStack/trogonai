//! Grok subscription access: loading, renewing, and browser sign-in helpers.

use std::time::Duration;

use serde_json::{Map, Value};
use trogonai_harness_host::{CancelToken, Environment, Tracer, trace_log};
use trogonai_harness_types::{Credential, UnixMillis};

use crate::chatgpt_oauth::{ClassifiedCallback, SubscriptionRefresh};
use crate::credential_types::CredentialError;
use crate::form::FormBody;
use crate::oauth::{OAuthError, TokenTypeHint, revoke_token};
use crate::oauth_query::{QueryError, query_value};
use crate::session::is_loopback_http_endpoint;
use crate::session_store::DeleteOutcome;
use crate::session_store::StoreError;
use crate::subscription_session::{SubscriptionSession, valid_account_id};
use crate::subscription_session_store::{SubscriptionSessionMutation, SubscriptionSessionStore};
use crate::transport::{Authorization, Disposition, Method, OAuthTransport, Request};

mod constants;
pub use constants::{BROWSER_LOGIN_TIMEOUT, BROWSER_SCOPE, CLIENT_ID, ISSUER_URL, REVOKE_URL, TOKEN_URL, USERINFO_URL};
use constants::{E2E_REVOKE_URL_VARIABLE, E2E_TOKEN_URL_VARIABLE, E2E_USERINFO_URL_VARIABLE, TRACE_SCOPE};

/// What happened when signing out of Grok.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrokLogoutResult {
    /// Whether the local session file was removed.
    pub deletion: DeleteOutcome,
    /// Whether the refresh token could not be revoked at the issuer.
    pub revocation_failed: bool,
}

/// Signs out of Grok: revokes the refresh token when readable, then deletes the session file.
///
/// # Errors
///
/// [`StoreError`] when the session lock or deletion fails.
pub async fn logout(
    store: &SubscriptionSessionStore,
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    cancel: &CancelToken,
) -> Result<GrokLogoutResult, StoreError> {
    let Some(mutation) = store.begin_existing(cancel).await? else {
        return Ok(GrokLogoutResult {
            deletion: DeleteOutcome::Missing,
            revocation_failed: false,
        });
    };

    let mut revocation_failed = false;
    match mutation.load().await {
        Ok(Some(session)) => {
            if revoke_grok_refresh_token(transport, env, &session.refresh_token)
                .await
                .is_err()
            {
                revocation_failed = true;
            }
        }
        Ok(None) => {}
        Err(_) => revocation_failed = true,
    }

    let deletion = mutation.delete().await?;
    Ok(GrokLogoutResult {
        deletion,
        revocation_failed,
    })
}

/// Why a Grok browser callback could not be accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GrokCallbackError {
    /// The target was not a Grok callback.
    #[error("the Grok callback target was not recognized")]
    InvalidCallback,
    /// The state parameter did not match the attempt in flight.
    #[error("the Grok callback state did not match")]
    StateMismatch,
    /// The provider answered with an OAuth error for this attempt.
    #[error("Grok authorization was denied")]
    AuthorizationFailed,
}

/// The authorization code a Grok browser redirect carried.
#[derive(Debug)]
pub struct GrokBrowserCallback {
    /// The code to exchange for tokens.
    pub code: Credential,
}

/// Reads the authorization code out of one Grok browser redirect target.
///
/// # Errors
///
/// [`GrokCallbackError`] when the path, query, or state is wrong.
pub fn parse_grok_browser_callback(
    target: &str,
    expected_state: &str,
) -> Result<GrokBrowserCallback, GrokCallbackError> {
    const PREFIX: &str = "/callback?";
    if !target.starts_with(PREFIX) || target.contains('#') {
        return Err(GrokCallbackError::InvalidCallback);
    }
    let query = &target[PREFIX.len()..];
    if query_value(query, "error").map_err(map_query_error)?.is_some() {
        let denial_state = query_value(query, "state")
            .map_err(map_query_error)?
            .ok_or(GrokCallbackError::InvalidCallback)?;
        if denial_state.expose_text() != expected_state {
            return Err(GrokCallbackError::StateMismatch);
        }
        return Err(GrokCallbackError::AuthorizationFailed);
    }
    let code = query_value(query, "code")
        .map_err(map_query_error)?
        .ok_or(GrokCallbackError::InvalidCallback)?;
    let state = query_value(query, "state")
        .map_err(map_query_error)?
        .ok_or(GrokCallbackError::InvalidCallback)?;
    if state.expose_text() != expected_state {
        return Err(GrokCallbackError::StateMismatch);
    }
    Credential::new(code.expose_text())
        .map(|code| GrokBrowserCallback { code })
        .map_err(|_| GrokCallbackError::InvalidCallback)
}

/// Classifies a Grok browser redirect.
#[must_use]
pub fn classify_grok_browser_callback(
    target: &str,
    expected_state: &str,
) -> ClassifiedCallback<GrokBrowserCallback, GrokCallbackError> {
    match parse_grok_browser_callback(target, expected_state) {
        Ok(callback) => ClassifiedCallback::Accepted(callback),
        Err(GrokCallbackError::InvalidCallback) => ClassifiedCallback::Unrelated,
        Err(error) => ClassifiedCallback::Failed(error),
    }
}

/// Tokens returned from exchanging a Grok authorization code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokAuthorizationCodeTokens {
    /// The access token.
    pub access_token: Credential,
    /// The refresh token.
    pub refresh_token: Credential,
    /// How long the access token lasts, in seconds.
    pub expires_in_seconds: i64,
}

/// Exchanges a Grok browser authorization code for tokens.
///
/// # Errors
///
/// [`OAuthError`] when the request fails or the response is not usable.
pub async fn exchange_grok_authorization_code(
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    authorization_code: &Credential,
    code_verifier: &str,
    redirect_uri: &str,
    deadline: Option<Duration>,
) -> Result<GrokAuthorizationCodeTokens, OAuthError> {
    let mut form = FormBody::new();
    form.field("grant_type", "authorization_code")
        .field("client_id", CLIENT_ID)
        .field("code", authorization_code.expose())
        .field("code_verifier", code_verifier)
        .field("redirect_uri", redirect_uri);
    let endpoint = configured_endpoint(env, E2E_TOKEN_URL_VARIABLE, TOKEN_URL)?;
    request_token_at(transport, &endpoint, form.as_text(), deadline).await
}

/// Builds the Grok browser authorization URL for one PKCE attempt.
#[must_use]
pub fn build_browser_authorization_url(issuer: &str, redirect_uri: &str, code_challenge: &str, state: &str) -> String {
    let issuer = issuer.trim_end_matches('/');
    let mut url = format!("{issuer}/oauth2/authorize?");
    let mut form = FormBody::new();
    form.field("response_type", "code")
        .field("client_id", CLIENT_ID)
        .field("redirect_uri", redirect_uri)
        .field("scope", BROWSER_SCOPE)
        .field("code_challenge", code_challenge)
        .field("code_challenge_method", "S256")
        .field("state", state)
        .field("referrer", "trogonai");
    url.push_str(form.as_text());
    url
}

fn map_query_error(error: QueryError) -> GrokCallbackError {
    match error {
        QueryError::Invalid => GrokCallbackError::InvalidCallback,
    }
}

/// Renews and reads a Grok subscription session.
pub async fn load_grok_access(
    store: &SubscriptionSessionStore,
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    clock: &dyn trogonai_harness_host::Clock,
    mode: SubscriptionRefresh,
    cancel: &trogonai_harness_host::CancelToken,
    tracer: &Tracer,
) -> Result<Option<crate::chatgpt_oauth::LoadedSubscriptionAccess>, CredentialError> {
    if mode == SubscriptionRefresh::Stored {
        let Some(session) = store.read().await else {
            return Ok(None);
        };
        return Ok(Some(access_from_session(session)));
    }

    let Some(mutation) = store.begin_existing(cancel).await? else {
        return Ok(None);
    };
    let Some(mut session) = mutation.load().await? else {
        return Ok(None);
    };

    if matches!(mode, SubscriptionRefresh::Force) || session.expired(crate::oauth::now_on(clock)) {
        refresh_grok_session(transport, env, &mutation, &mut session, tracer, clock).await?;
    }
    Ok(Some(access_from_session(session)))
}

fn access_from_session(session: SubscriptionSession) -> crate::chatgpt_oauth::LoadedSubscriptionAccess {
    let refresh_after = crate::subscription_session::subscription_refresh_deadline(session.expires_at);
    crate::chatgpt_oauth::LoadedSubscriptionAccess {
        access_token: session.access_token,
        account_id: session.account_id,
        refresh_after,
    }
}

async fn refresh_grok_session(
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    mutation: &SubscriptionSessionMutation<'_>,
    session: &mut SubscriptionSession,
    tracer: &Tracer,
    clock: &dyn trogonai_harness_host::Clock,
) -> Result<(), CredentialError> {
    let mut form = FormBody::new();
    form.field("grant_type", "refresh_token")
        .field("client_id", CLIENT_ID)
        .field("refresh_token", session.refresh_token.expose());

    let refreshed = match request_refresh_token(transport, env, form.as_text()).await {
        Ok(token) => token,
        Err(OAuthError::InvalidGrant) | Err(OAuthError::InvalidResponse) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "retiring terminal Grok session reason={}",
                CredentialError::OAuth(OAuthError::InvalidGrant).name()
            );
            retire_subscription_session(mutation, tracer).await?;
            return Err(CredentialError::OAuth(OAuthError::InvalidGrant));
        }
        Err(error) => return Err(error.into()),
    };

    let replacement = match refresh_replacement(transport, env, &refreshed, session, crate::oauth::now_on(clock)).await
    {
        Ok(replacement) => replacement,
        Err(RefreshReplacementError::AccountChanged) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "retiring unusable Grok refresh reason=GrokAccountChanged"
            );
            retire_subscription_session(mutation, tracer).await?;
            return Err(CredentialError::OAuth(OAuthError::InvalidGrant));
        }
        Err(RefreshReplacementError::InvalidResponse) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "retiring unusable Grok refresh reason=InvalidGrokOAuthResponse"
            );
            retire_subscription_session(mutation, tracer).await?;
            return Err(CredentialError::OAuth(OAuthError::InvalidResponse));
        }
    };

    if let Err(error) = mutation.save(&replacement).await {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "retiring Grok session after refresh save failed err={}",
            error.name()
        );
        if retire_subscription_session(mutation, tracer).await.is_err() {
            trace_log!(tracer, TRACE_SCOPE, "Grok session retirement failed");
        }
        return Err(CredentialError::SessionCleanupUncertain);
    }

    *session = replacement;
    Ok(())
}

enum RefreshReplacementError {
    AccountChanged,
    InvalidResponse,
}

async fn refresh_replacement(
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    token: &RefreshTokenResponse,
    current: &SubscriptionSession,
    now: UnixMillis,
) -> Result<SubscriptionSession, RefreshReplacementError> {
    let account_id = fetch_account_id(transport, env, token.access_token.expose())
        .await
        .map_err(|_| RefreshReplacementError::InvalidResponse)?;
    if account_id != current.account_id {
        return Err(RefreshReplacementError::AccountChanged);
    }
    let refresh_token = token
        .refresh_token
        .clone()
        .unwrap_or_else(|| current.refresh_token.clone());
    let expires_in = token.expires_in.ok_or(RefreshReplacementError::InvalidResponse)?;
    let duration_ms = expires_in
        .checked_mul(1_000)
        .ok_or(RefreshReplacementError::InvalidResponse)?;
    let expires_at = now
        .as_millis()
        .checked_add(duration_ms)
        .map(UnixMillis::new)
        .ok_or(RefreshReplacementError::InvalidResponse)?;
    Ok(SubscriptionSession {
        access_token: token.access_token.clone(),
        refresh_token,
        expires_at,
        account_id,
    })
}

struct RefreshTokenResponse {
    access_token: Credential,
    refresh_token: Option<Credential>,
    expires_in: Option<i64>,
}

async fn request_refresh_token(
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    payload: &str,
) -> Result<RefreshTokenResponse, OAuthError> {
    let endpoint = configured_endpoint(env, E2E_TOKEN_URL_VARIABLE, TOKEN_URL)?;
    let body = request_accepted(transport, Method::PostForm, &endpoint, payload, None).await?;
    parse_refresh_response(body.expose_text())
}

async fn request_token_at(
    transport: &dyn OAuthTransport,
    endpoint_url: &str,
    payload: &str,
    deadline: Option<Duration>,
) -> Result<GrokAuthorizationCodeTokens, OAuthError> {
    let body = request_accepted(transport, Method::PostForm, endpoint_url, payload, deadline).await?;
    parse_authorization_code_response(body.expose_text())
}

async fn request_accepted(
    transport: &dyn OAuthTransport,
    method: Method,
    url: &str,
    payload: &str,
    deadline: Option<Duration>,
) -> Result<crate::secret::SecretBytes, OAuthError> {
    let response = transport
        .execute(Request {
            method,
            url,
            payload: Some(payload),
            authorization: None,
            deadline,
        })
        .await?;
    if response.disposition() != Disposition::Accepted {
        if response.body().expose_text().contains("\"invalid_grant\"") {
            return Err(OAuthError::InvalidGrant);
        }
        return Err(OAuthError::RequestFailed);
    }
    Ok(response.into_body())
}

fn parse_authorization_code_response(body: &str) -> Result<GrokAuthorizationCodeTokens, OAuthError> {
    let value: Value = serde_json::from_str(body).map_err(|_| OAuthError::InvalidResponse)?;
    let object = value.as_object().ok_or(OAuthError::InvalidResponse)?;
    let access_token = required_credential(object, "access_token")?;
    let refresh_token = required_credential(object, "refresh_token")?;
    let expires_in = object
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .ok_or(OAuthError::InvalidResponse)?;
    Ok(GrokAuthorizationCodeTokens {
        access_token,
        refresh_token,
        expires_in_seconds: expires_in,
    })
}

/// Reads the Grok account id from the userinfo endpoint.
pub async fn fetch_account_id(
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    access_token: &str,
) -> Result<String, OAuthError> {
    let endpoint = configured_endpoint(env, E2E_USERINFO_URL_VARIABLE, USERINFO_URL)?;
    let credential = Credential::new(access_token).map_err(|_| OAuthError::InvalidResponse)?;
    let response = transport
        .execute(Request {
            method: Method::Get,
            url: &endpoint,
            payload: None,
            authorization: Some(Authorization::Bearer(&credential)),
            deadline: None,
        })
        .await?;
    if response.disposition() != Disposition::Accepted {
        return Err(OAuthError::RequestFailed);
    }
    let value: Value = serde_json::from_str(response.body().expose_text()).map_err(|_| OAuthError::InvalidResponse)?;
    let object = value.as_object().ok_or(OAuthError::InvalidResponse)?;
    let account_id = object
        .get("sub")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(OAuthError::InvalidResponse)?;
    if !valid_account_id(account_id) {
        return Err(OAuthError::InvalidResponse);
    }
    Ok(account_id.to_owned())
}

fn parse_refresh_response(body: &str) -> Result<RefreshTokenResponse, OAuthError> {
    let value: Value = serde_json::from_str(body).map_err(|_| OAuthError::InvalidResponse)?;
    let object = value.as_object().ok_or(OAuthError::InvalidResponse)?;
    let access_token = required_credential(object, "access_token")?;
    let refresh_token = optional_credential(object, "refresh_token");
    let expires_in = object
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0);
    Ok(RefreshTokenResponse {
        access_token,
        refresh_token,
        expires_in,
    })
}

async fn revoke_grok_refresh_token(
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    token: &Credential,
) -> Result<(), OAuthError> {
    let endpoint = configured_endpoint(env, E2E_REVOKE_URL_VARIABLE, REVOKE_URL)?;
    revoke_token(transport, &endpoint, CLIENT_ID, token, TokenTypeHint::RefreshToken).await
}

fn configured_endpoint(env: &dyn Environment, variable: &str, default_url: &str) -> Result<String, OAuthError> {
    let candidate = env.var(variable).unwrap_or_else(|| default_url.to_owned());
    if env.var(variable).is_some() && !is_loopback_http_endpoint(&candidate) {
        return Err(OAuthError::RequestFailed);
    }
    Ok(candidate)
}

async fn retire_subscription_session(
    mutation: &SubscriptionSessionMutation<'_>,
    tracer: &Tracer,
) -> Result<(), CredentialError> {
    match mutation.delete().await {
        Ok(DeleteOutcome::Deleted) | Ok(DeleteOutcome::Missing) => Ok(()),
        Ok(DeleteOutcome::DeletedNotDurable) | Err(_) => {
            trace_log!(tracer, TRACE_SCOPE, "Grok session retirement uncertain");
            Err(CredentialError::SessionCleanupUncertain)
        }
    }
}

fn required_credential(object: &Map<String, Value>, key: &str) -> Result<Credential, OAuthError> {
    let value = object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(OAuthError::InvalidResponse)?;
    Credential::new(value).map_err(|_| OAuthError::InvalidResponse)
}

fn optional_credential(object: &Map<String, Value>, key: &str) -> Option<Credential> {
    let value = object.get(key).and_then(Value::as_str)?;
    if value.is_empty() {
        return None;
    }
    Credential::new(value).ok()
}

#[cfg(test)]
mod tests;
