//! Codex subscription access: loading, renewing, and browser sign-in helpers.

use std::time::Duration;

use serde_json::{Map, Value};
use trogonai_harness_host::{Environment, Tracer, trace_log};
use trogonai_harness_types::{Credential, UnixMillis};

use crate::credential_types::CredentialError;
use crate::form::FormBody;
use crate::oauth::OAuthError;
use crate::oauth_query::{QueryError, query_value};
use crate::session::is_loopback_http_endpoint;
use crate::session_store::DeleteOutcome;
use crate::subscription_session::SubscriptionSession;
use crate::subscription_session_store::{SubscriptionSessionMutation, SubscriptionSessionStore};
use crate::transport::{Disposition, Method, OAuthTransport, Request};

mod constants;
pub use constants::{BROWSER_CALLBACK_PORTS, BROWSER_LOGIN_TIMEOUT, BROWSER_SCOPE, CLIENT_ID, ISSUER_URL, TOKEN_URL};
use constants::{E2E_TOKEN_URL_VARIABLE, JWT_AUTH_CLAIM, TRACE_SCOPE};

/// Why a Codex browser callback could not be accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ChatGptCallbackError {
    /// The target was not a Codex callback.
    #[error("the Codex callback target was not recognized")]
    InvalidCallback,
    /// The state parameter did not match the attempt in flight.
    #[error("the Codex callback state did not match")]
    StateMismatch,
    /// The provider answered with an OAuth error for this attempt.
    #[error("Codex authorization was denied")]
    AuthorizationFailed,
}

/// The authorization code a Codex browser redirect carried.
#[derive(Debug)]
pub struct ChatGptBrowserCallback {
    /// The code to exchange for tokens.
    pub code: Credential,
}

/// How one browser redirect target should be treated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassifiedCallback<T, E> {
    /// The redirect belongs to the attempt in flight.
    Accepted(T),
    /// The redirect is for another attempt or path.
    Unrelated,
    /// The redirect belongs to this attempt but cannot be completed.
    Failed(E),
}

/// Reads the authorization code out of one Codex browser redirect target.
///
/// # Errors
///
/// [`ChatGptCallbackError`] when the path, query, or state is wrong.
pub fn parse_chatgpt_browser_callback(
    target: &str,
    expected_state: &str,
) -> Result<ChatGptBrowserCallback, ChatGptCallbackError> {
    const PREFIX: &str = "/auth/callback?";
    if !target.starts_with(PREFIX) || target.contains('#') {
        return Err(ChatGptCallbackError::InvalidCallback);
    }
    let query = &target[PREFIX.len()..];
    if query_value(query, "error").map_err(map_query_error)?.is_some() {
        let denial_state = query_value(query, "state")
            .map_err(map_query_error)?
            .ok_or(ChatGptCallbackError::InvalidCallback)?;
        let state = denial_state.expose_text();
        if state != expected_state {
            return Err(ChatGptCallbackError::InvalidCallback);
        }
        return Err(ChatGptCallbackError::AuthorizationFailed);
    }
    let code = query_value(query, "code")
        .map_err(map_query_error)?
        .ok_or(ChatGptCallbackError::InvalidCallback)?;
    let state = query_value(query, "state")
        .map_err(map_query_error)?
        .ok_or(ChatGptCallbackError::InvalidCallback)?;
    if state.expose_text() != expected_state {
        return Err(ChatGptCallbackError::StateMismatch);
    }
    Credential::new(code.expose_text())
        .map(|code| ChatGptBrowserCallback { code })
        .map_err(|_| ChatGptCallbackError::InvalidCallback)
}

/// Classifies a Codex browser redirect.
#[must_use]
pub fn classify_chatgpt_browser_callback(
    target: &str,
    expected_state: &str,
) -> ClassifiedCallback<ChatGptBrowserCallback, ChatGptCallbackError> {
    match parse_chatgpt_browser_callback(target, expected_state) {
        Ok(callback) => ClassifiedCallback::Accepted(callback),
        Err(ChatGptCallbackError::InvalidCallback | ChatGptCallbackError::StateMismatch) => {
            ClassifiedCallback::Unrelated
        }
        Err(error) => ClassifiedCallback::Failed(error),
    }
}

/// Tokens returned from exchanging a Codex authorization code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatGptAuthorizationCodeTokens {
    /// The access token.
    pub access_token: Credential,
    /// The refresh token.
    pub refresh_token: Credential,
    /// How long the access token lasts, in seconds.
    pub expires_in_seconds: i64,
}

/// Exchanges a Codex browser authorization code for tokens.
///
/// # Errors
///
/// [`OAuthError`] when the request fails or the response is not usable.
pub async fn exchange_chatgpt_authorization_code(
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    authorization_code: &Credential,
    code_verifier: &str,
    redirect_uri: &str,
    deadline: Option<Duration>,
) -> Result<ChatGptAuthorizationCodeTokens, OAuthError> {
    let mut form = FormBody::new();
    form.field("grant_type", "authorization_code")
        .field("client_id", CLIENT_ID)
        .field("code", authorization_code.expose())
        .field("code_verifier", code_verifier)
        .field("redirect_uri", redirect_uri);
    let endpoint = configured_endpoint(env, E2E_TOKEN_URL_VARIABLE, TOKEN_URL)?;
    request_token_at(transport, &endpoint, form.as_text(), deadline).await
}

/// Builds the Codex browser authorization URL for one PKCE attempt.
#[must_use]
pub fn build_browser_authorization_url(issuer: &str, redirect_uri: &str, code_challenge: &str, state: &str) -> String {
    let issuer = issuer.trim_end_matches('/');
    let mut url = format!("{issuer}/oauth/authorize?");
    let mut form = FormBody::new();
    form.field("response_type", "code")
        .field("client_id", CLIENT_ID)
        .field("redirect_uri", redirect_uri)
        .field("scope", BROWSER_SCOPE)
        .field("code_challenge", code_challenge)
        .field("code_challenge_method", "S256")
        .field("id_token_add_organizations", "true")
        .field("codex_cli_simplified_flow", "true")
        .field("state", state)
        .field("originator", "trogonai");
    url.push_str(form.as_text());
    url
}

fn map_query_error(error: QueryError) -> ChatGptCallbackError {
    match error {
        QueryError::Invalid => ChatGptCallbackError::InvalidCallback,
    }
}

/// Whether a stored session is read as-is or renewed first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionRefresh {
    /// Read without renewing.
    Stored,
    /// Renew only when expired.
    IfNeeded,
    /// Renew whether or not expired.
    Force,
}

/// Renews and reads a Codex subscription session.
pub async fn load_chatgpt_access(
    store: &SubscriptionSessionStore,
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    clock: &dyn trogonai_harness_host::Clock,
    mode: SubscriptionRefresh,
    cancel: &trogonai_harness_host::CancelToken,
    tracer: &Tracer,
) -> Result<Option<LoadedSubscriptionAccess>, CredentialError> {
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
        refresh_chatgpt_session(transport, env, &mutation, &mut session, tracer, clock).await?;
    }
    Ok(Some(access_from_session(session)))
}

/// A subscription credential ready to become a [`SelectedCredential`].
pub struct LoadedSubscriptionAccess {
    /// The access token.
    pub access_token: Credential,
    /// The account the subscription speaks for.
    pub account_id: String,
    /// When the access token has to be renewed by.
    pub refresh_after: UnixMillis,
}

fn access_from_session(session: SubscriptionSession) -> LoadedSubscriptionAccess {
    let refresh_after = crate::subscription_session::subscription_refresh_deadline(session.expires_at);
    LoadedSubscriptionAccess {
        access_token: session.access_token,
        account_id: session.account_id,
        refresh_after,
    }
}

async fn refresh_chatgpt_session(
    transport: &dyn OAuthTransport,
    env: &dyn Environment,
    mutation: &SubscriptionSessionMutation<'_>,
    session: &mut SubscriptionSession,
    tracer: &Tracer,
    clock: &dyn trogonai_harness_host::Clock,
) -> Result<(), CredentialError> {
    let payload = format!(
        r#"{{"client_id":"{CLIENT_ID}","grant_type":"refresh_token","refresh_token":{}}}"#,
        json_string(session.refresh_token.expose())
    );

    let refreshed = match request_refresh_token(transport, env, &payload).await {
        Ok(token) => token,
        Err(OAuthError::InvalidGrant) | Err(OAuthError::InvalidResponse) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "retiring terminal Codex session reason={}",
                CredentialError::OAuth(OAuthError::InvalidGrant).name()
            );
            retire_subscription_session(mutation, tracer, "Codex").await?;
            return Err(CredentialError::OAuth(OAuthError::InvalidGrant));
        }
        Err(error) => return Err(error.into()),
    };

    let replacement = match refresh_replacement(env, &refreshed, session, crate::oauth::now_on(clock)) {
        Ok(replacement) => replacement,
        Err(RefreshReplacementError::AccountChanged) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "retiring unusable Codex refresh reason=ChatGptAccountChanged"
            );
            retire_subscription_session(mutation, tracer, "Codex").await?;
            return Err(CredentialError::OAuth(OAuthError::InvalidGrant));
        }
        Err(RefreshReplacementError::InvalidResponse) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "retiring unusable Codex refresh reason=InvalidChatGptOAuthResponse"
            );
            retire_subscription_session(mutation, tracer, "Codex").await?;
            return Err(CredentialError::OAuth(OAuthError::InvalidResponse));
        }
    };

    if let Err(error) = mutation.save(&replacement).await {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "retiring Codex session after refresh save failed err={}",
            error.name()
        );
        if retire_subscription_session(mutation, tracer, "Codex").await.is_err() {
            trace_log!(tracer, TRACE_SCOPE, "Codex session retirement failed");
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

fn refresh_replacement(
    _env: &dyn Environment,
    token: &RefreshTokenResponse,
    current: &SubscriptionSession,
    now: UnixMillis,
) -> Result<SubscriptionSession, RefreshReplacementError> {
    let account_id =
        extract_account_id(token.access_token.expose()).map_err(|_| RefreshReplacementError::InvalidResponse)?;
    if account_id != current.account_id {
        return Err(RefreshReplacementError::AccountChanged);
    }
    let refresh_token = token
        .refresh_token
        .clone()
        .unwrap_or_else(|| current.refresh_token.clone());
    let expires_at = if let Some(expires_in) = token.expires_in {
        expires_in
            .checked_mul(1_000)
            .and_then(|duration| now.as_millis().checked_add(duration))
            .map(UnixMillis::new)
            .ok_or(RefreshReplacementError::InvalidResponse)?
    } else {
        access_token_expires_at(token.access_token.expose()).map_err(|_| RefreshReplacementError::InvalidResponse)?
    };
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
    let body = request_accepted(transport, Method::PostJson, &endpoint, payload, None).await?;
    parse_refresh_response(body.expose_text())
}

async fn request_token_at(
    transport: &dyn OAuthTransport,
    endpoint_url: &str,
    payload: &str,
    deadline: Option<Duration>,
) -> Result<ChatGptAuthorizationCodeTokens, OAuthError> {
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
        if method == Method::PostJson && chatgpt_refresh_requires_sign_in(response.body().expose_text()) {
            return Err(OAuthError::InvalidGrant);
        }
        return Err(OAuthError::RequestFailed);
    }
    Ok(response.into_body())
}

fn parse_authorization_code_response(body: &str) -> Result<ChatGptAuthorizationCodeTokens, OAuthError> {
    let value: Value = serde_json::from_str(body).map_err(|_| OAuthError::InvalidResponse)?;
    let object = value.as_object().ok_or(OAuthError::InvalidResponse)?;
    let access_token = required_credential(object, "access_token")?;
    let refresh_token = required_credential(object, "refresh_token")?;
    let expires_in = object
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .ok_or(OAuthError::InvalidResponse)?;
    Ok(ChatGptAuthorizationCodeTokens {
        access_token,
        refresh_token,
        expires_in_seconds: expires_in,
    })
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

fn chatgpt_refresh_requires_sign_in(body: &str) -> bool {
    [
        "\"refresh_token_expired\"",
        "\"refresh_token_reused\"",
        "\"refresh_token_invalidated\"",
        "\"invalid_grant\"",
    ]
    .iter()
    .any(|code| body.contains(code))
}

/// The account named in a Codex access token.
pub fn extract_account_id(token: &str) -> Result<String, OAuthError> {
    let payload = decode_jwt_payload(token)?;
    let value: Value = serde_json::from_slice(&payload).map_err(|_| OAuthError::InvalidResponse)?;
    let object = value.as_object().ok_or(OAuthError::InvalidResponse)?;
    let claim = object
        .get(JWT_AUTH_CLAIM)
        .and_then(Value::as_object)
        .ok_or(OAuthError::InvalidResponse)?;
    let account_id = claim
        .get("chatgpt_account_id")
        .and_then(Value::as_str)
        .filter(|value| crate::subscription_session::valid_account_id(value))
        .ok_or(OAuthError::InvalidResponse)?;
    Ok(account_id.to_owned())
}

fn access_token_expires_at(token: &str) -> Result<UnixMillis, OAuthError> {
    let payload = decode_jwt_payload(token)?;
    let value: Value = serde_json::from_slice(&payload).map_err(|_| OAuthError::InvalidResponse)?;
    let object = value.as_object().ok_or(OAuthError::InvalidResponse)?;
    let exp = object
        .get("exp")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .ok_or(OAuthError::InvalidResponse)?;
    exp.checked_mul(1_000)
        .map(UnixMillis::new)
        .ok_or(OAuthError::InvalidResponse)
}

/// The claims out of a signed JWT, which is `header.payload.signature`.
///
/// The signature segment is required rather than refused: every token the issuer mints carries
/// one, so a decoder that accepts only two segments rejects every real Codex access token and
/// fails the sign-in after the browser has already succeeded.
fn decode_jwt_payload(token: &str) -> Result<Vec<u8>, OAuthError> {
    let mut parts = token.split('.');
    let _header = parts.next().ok_or(OAuthError::InvalidResponse)?;
    let payload = parts.next().ok_or(OAuthError::InvalidResponse)?;
    let _signature = parts.next().ok_or(OAuthError::InvalidResponse)?;
    if parts.next().is_some() {
        return Err(OAuthError::InvalidResponse);
    }
    decode_base64url(payload)
}

fn decode_base64url(input: &str) -> Result<Vec<u8>, OAuthError> {
    let mut padded = input.to_owned();
    while !padded.is_empty() && !padded.len().is_multiple_of(4) {
        padded.push('=');
    }
    let mut output = Vec::with_capacity(padded.len() * 3 / 4);
    let mut buffer = 0_u32;
    let mut bits = 0_u32;
    for byte in padded.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => continue,
            _ => return Err(OAuthError::InvalidResponse),
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Ok(output)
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
    label: &str,
) -> Result<(), CredentialError> {
    match mutation.delete().await {
        Ok(DeleteOutcome::Deleted) | Ok(DeleteOutcome::Missing) => Ok(()),
        Ok(DeleteOutcome::DeletedNotDurable) | Err(_) => {
            trace_log!(tracer, TRACE_SCOPE, "{label} session retirement uncertain");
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

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

#[cfg(test)]
mod tests;
