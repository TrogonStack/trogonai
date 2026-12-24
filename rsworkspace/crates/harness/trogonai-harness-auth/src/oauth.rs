//! The OAuth 2.0 device authorization flow, without a browser redirect.
//!
//! The parsers are strict in a way that matters. A field that is present but
//! empty is a malformed response rather than a missing one, `null` is the same
//! as absent, and a number that is not an integer is not a number: an issuer
//! that answers `{"expires_in": null}` should not turn into a session that
//! expires at the epoch.

use std::time::Duration;

use serde_json::{Map, Value};
use trogonai_harness_types::{Credential, UnixMillis};

use crate::form::FormBody;
use crate::secret::SecretBytes;
use crate::transport::{Disposition, Method, OAuthTransport, Request, TransportError};

mod constants;
use constants::DEFAULT_POLL_INTERVAL;
pub use constants::DEFAULT_SCOPE;

/// What the host clock says, in the milliseconds the flow counts in.
pub(crate) fn now_on(clock: &dyn trogonai_harness_host::Clock) -> UnixMillis {
    UnixMillis::from_system_time(clock.now()).unwrap_or_else(|| UnixMillis::new(0))
}

/// The first requested scope the issuer did not grant.
///
/// A silently reduced grant is otherwise invisible until some later request
/// fails with a 401, at which point the failure looks like an expired token
/// rather than a scope that was never given.
#[must_use]
pub fn missing_granted_scope<'a>(requested: &'a str, granted: &str) -> Option<&'a str> {
    scopes(requested).find(|wanted| !scopes(granted).any(|held| held == *wanted))
}

/// Splits a scope list on spaces, ignoring runs of them.
///
/// A tab in a scope list is part of a scope name, not a separator, so a granted
/// `"openid\toffline_access"` matches neither scope rather than both.
fn scopes(list: &str) -> impl Iterator<Item = &str> {
    list.split(' ').filter(|scope| !scope.is_empty())
}

/// Why a step of the flow did not produce what it was asked for.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OAuthError {
    /// The metadata document named an issuer other than the one asked.
    ///
    /// A mixup here is how a token meant for one issuer ends up being sent to
    /// another, so it is fatal rather than a warning.
    #[error("the issuer's metadata names a different issuer")]
    InvalidIssuer,
    /// A response was not the shape this step of the flow requires.
    #[error("the issuer's response was not valid OAuth")]
    InvalidResponse,
    /// The person has not finished at the verification page yet.
    #[error("authorization is still pending")]
    AuthorizationPending,
    /// The issuer wants to be polled less often.
    #[error("the issuer asked for a slower poll")]
    SlowDown,
    /// The person refused.
    #[error("authorization was denied")]
    AccessDenied,
    /// The device code has expired, so the flow has to start again.
    #[error("the device code expired")]
    ExpiredToken,
    /// The issuer does not recognise this client.
    #[error("the issuer rejected the client")]
    InvalidClient,
    /// The authorization grant is invalid, expired, revoked, or otherwise unusable.
    #[error("the issuer rejected the authorization grant")]
    InvalidGrant,
    /// The issuer refused for a reason the flow does not act on.
    #[error("the OAuth request was rejected")]
    RequestFailed,
    /// The request never reached the issuer.
    #[error(transparent)]
    Transport(#[from] TransportError),
}

/// Where an issuer's endpoints are.
///
/// The endpoints are read from the issuer's own discovery document rather than hardcoded, which
/// is what lets a self-hosted deployment be signed into at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    /// The issuer the document claims to be, which has to be the one asked.
    pub issuer: String,
    /// Where to ask for a device code.
    pub device_authorization_endpoint: String,
    /// Where to exchange a device code, and where to refresh.
    pub token_endpoint: String,
    /// Where to revoke a token, when the issuer offers that at all.
    pub revocation_endpoint: Option<String>,
}

/// A device code, and what to tell the person waiting behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAuthorization {
    /// The secret half, which is posted back while polling.
    pub device_code: Credential,
    /// The short code the person types at the verification page.
    pub user_code: String,
    /// Where the person goes to type it.
    pub verification_uri: String,
    /// Where the person goes with the code already filled in, when the issuer
    /// offers that.
    pub verification_uri_complete: Option<String>,
    /// How long the device code lasts.
    ///
    /// Seconds, unvalidated, exactly as the issuer sent it.
    /// [`expiry_timestamp`] is where a nonsensical duration is refused, so that
    /// a response is refused for being unusable rather than for being unusual.
    pub expires_in_seconds: i64,
    /// How long to wait between polls.
    pub interval_seconds: i64,
}

/// What signing in came back with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSet {
    /// The token requests are made with.
    pub access_token: Credential,
    /// The token the access token is renewed with, when the grant included one.
    pub refresh_token: Option<Credential>,
    /// How long the access token lasts, in seconds.
    pub expires_in_seconds: i64,
    /// What the issuer actually granted, which may be less than was asked.
    pub scope: String,
    /// The token type, which has to be a bearer token.
    ///
    /// Kept although it is checked at parse time, because the session record
    /// carries it back out and a stored session is read by builds that check
    /// different things.
    pub token_type: String,
}

/// What one poll found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollResult {
    /// The person has not finished yet.
    Pending,
    /// The issuer wants a slower poll.
    SlowDown,
    /// The person finished, and this is the grant.
    Success(TokenSet),
}

/// Which token is being revoked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenTypeHint {
    /// The access token.
    AccessToken,
    /// The refresh token, revoking the whole grant with it.
    RefreshToken,
}

impl TokenTypeHint {
    /// The value the issuer expects in the `token_type_hint` field.
    #[must_use]
    pub const fn as_form_value(self) -> &'static str {
        match self {
            Self::AccessToken => "access_token",
            Self::RefreshToken => "refresh_token",
        }
    }
}

/// When something granted now will expire.
///
/// Refuses a duration that is not positive, and refuses one that would run off
/// the end of the representable range, because both would otherwise produce a
/// moment in the past: a token that is already expired the instant it is stored
/// sends the caller into a refresh loop it cannot leave.
pub fn expiry_timestamp(now: UnixMillis, expires_in_seconds: i64) -> Result<UnixMillis, OAuthError> {
    if expires_in_seconds <= 0 {
        return Err(OAuthError::InvalidResponse);
    }
    let duration_ms = expires_in_seconds
        .checked_mul(1_000)
        .ok_or(OAuthError::InvalidResponse)?;
    now.as_millis()
        .checked_add(duration_ms)
        .map(UnixMillis::new)
        .ok_or(OAuthError::InvalidResponse)
}

/// Reads an issuer's discovery document.
///
/// The issuer in the document has to be byte-identical to the one asked for. A
/// trailing slash is a different issuer, which is the same rule the metadata
/// URL is built under.
pub async fn discover(transport: &dyn OAuthTransport, issuer: &str) -> Result<Metadata, OAuthError> {
    let url = format!("{issuer}/.well-known/openid-configuration");
    let body = fetch_json(transport, Method::Get, &url, None, None).await?;
    let metadata = parse_metadata(body.expose())?;
    if metadata.issuer != issuer {
        return Err(OAuthError::InvalidIssuer);
    }
    Ok(metadata)
}

/// Asks for a device code to show the person.
pub async fn request_device_authorization(
    transport: &dyn OAuthTransport,
    metadata: &Metadata,
    client_id: &str,
) -> Result<DeviceAuthorization, OAuthError> {
    let mut form = FormBody::new();
    form.field("client_id", client_id).field("scope", DEFAULT_SCOPE);
    let body = fetch_json(
        transport,
        Method::PostForm,
        &metadata.device_authorization_endpoint,
        Some(form.as_text()),
        None,
    )
    .await?;
    parse_device_authorization(body.expose())
}

/// Polls once for the grant behind a device code.
///
/// The two answers that mean "keep waiting" come back as answers rather than as
/// errors, because a caller that treated `authorization_pending` as a failure
/// would abandon a sign-in the moment it started working.
pub async fn poll_device_token(
    transport: &dyn OAuthTransport,
    metadata: &Metadata,
    client_id: &str,
    device_code: &Credential,
    deadline: Duration,
) -> Result<PollResult, OAuthError> {
    let mut form = FormBody::new();
    form.field("client_id", client_id)
        .field("grant_type", "urn:ietf:params:oauth:grant-type:device_code")
        .field("device_code", device_code.expose());
    let body = match fetch_json(
        transport,
        Method::PostForm,
        &metadata.token_endpoint,
        Some(form.as_text()),
        Some(deadline),
    )
    .await
    {
        Ok(body) => body,
        Err(OAuthError::AuthorizationPending) => return Ok(PollResult::Pending),
        Err(OAuthError::SlowDown) => return Ok(PollResult::SlowDown),
        Err(error) => return Err(error),
    };
    parse_token_set(body.expose()).map(PollResult::Success)
}

/// Trades a refresh token for a fresh grant.
pub async fn refresh_token(
    transport: &dyn OAuthTransport,
    metadata: &Metadata,
    client_id: &str,
    refresh_token: &Credential,
) -> Result<TokenSet, OAuthError> {
    let mut form = FormBody::new();
    form.field("client_id", client_id)
        .field("grant_type", "refresh_token")
        .field("refresh_token", refresh_token.expose());
    let body = fetch_json(
        transport,
        Method::PostForm,
        &metadata.token_endpoint,
        Some(form.as_text()),
        None,
    )
    .await?;
    parse_token_set(body.expose())
}

/// Tells the issuer to forget a token.
///
/// Takes the endpoint rather than the metadata, because revocation is optional:
/// the caller has already had to decide what to do about an issuer that offers
/// no revocation endpoint at all.
pub async fn revoke_token(
    transport: &dyn OAuthTransport,
    endpoint: &str,
    client_id: &str,
    token: &Credential,
    hint: TokenTypeHint,
) -> Result<(), OAuthError> {
    let mut form = FormBody::new();
    form.field("client_id", client_id)
        .field("token", token.expose())
        .field("token_type_hint", hint.as_form_value());
    fetch_json(transport, Method::PostForm, endpoint, Some(form.as_text()), None).await?;
    Ok(())
}

/// Reads a discovery document.
pub fn parse_metadata(bytes: &[u8]) -> Result<Metadata, OAuthError> {
    let object = object_of(bytes)?;
    Ok(Metadata {
        issuer: required_string(&object, "issuer")?.to_owned(),
        device_authorization_endpoint: required_string(&object, "device_authorization_endpoint")?.to_owned(),
        token_endpoint: required_string(&object, "token_endpoint")?.to_owned(),
        revocation_endpoint: optional_string(&object, "revocation_endpoint")?.map(str::to_owned),
    })
}

/// Reads a device authorization response.
pub fn parse_device_authorization(bytes: &[u8]) -> Result<DeviceAuthorization, OAuthError> {
    let object = object_of(bytes)?;
    Ok(DeviceAuthorization {
        device_code: credential(required_string(&object, "device_code")?)?,
        user_code: required_string(&object, "user_code")?.to_owned(),
        verification_uri: required_string(&object, "verification_uri")?.to_owned(),
        verification_uri_complete: optional_string(&object, "verification_uri_complete")?.map(str::to_owned),
        expires_in_seconds: required_integer(&object, "expires_in")?,
        interval_seconds: required_integer(&object, "interval").unwrap_or(DEFAULT_POLL_INTERVAL),
    })
}

/// Reads a token response.
pub fn parse_token_set(bytes: &[u8]) -> Result<TokenSet, OAuthError> {
    let object = object_of(bytes)?;
    let token_type = required_string(&object, "token_type")?;
    if !token_type.eq_ignore_ascii_case("Bearer") {
        return Err(OAuthError::InvalidResponse);
    }
    Ok(TokenSet {
        access_token: credential(required_string(&object, "access_token")?)?,
        refresh_token: optional_string(&object, "refresh_token")?.map(credential).transpose()?,
        expires_in_seconds: required_integer(&object, "expires_in")?,
        scope: optional_string(&object, "scope")?.unwrap_or_default().to_owned(),
        token_type: token_type.to_owned(),
    })
}

/// Sends one request and reads the body of a response that was accepted.
async fn fetch_json(
    transport: &dyn OAuthTransport,
    method: Method,
    url: &str,
    payload: Option<&str>,
    deadline: Option<Duration>,
) -> Result<SecretBytes, OAuthError> {
    let response = transport
        .execute(Request {
            method,
            url,
            payload,
            authorization: None,
            deadline,
        })
        .await?;
    match response.disposition() {
        Disposition::Accepted => Ok(response.into_body()),
        Disposition::Rejected => Err(rejection(response.body().expose())),
    }
}

/// What a refused request was refused for.
///
/// A function that cannot succeed is written as one that always answers.
fn rejection(body: &[u8]) -> OAuthError {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(body) else {
        return OAuthError::RequestFailed;
    };
    match object.get("error").and_then(Value::as_str) {
        Some("authorization_pending") => OAuthError::AuthorizationPending,
        Some("slow_down") => OAuthError::SlowDown,
        Some("access_denied") => OAuthError::AccessDenied,
        Some("expired_token") => OAuthError::ExpiredToken,
        Some("invalid_client") => OAuthError::InvalidClient,
        Some("invalid_grant") => OAuthError::InvalidGrant,
        _ => OAuthError::RequestFailed,
    }
}

/// The response as a JSON object, or nothing usable.
fn object_of(bytes: &[u8]) -> Result<Map<String, Value>, OAuthError> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(object)) => Ok(object),
        _ => Err(OAuthError::InvalidResponse),
    }
}

/// A field the response has to carry, non-empty.
fn required_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, OAuthError> {
    match object.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value),
        _ => Err(OAuthError::InvalidResponse),
    }
}

/// A field the response may leave out, but may not leave empty.
///
/// `null` is the same as absent, because that is what an issuer that has nothing
/// to say means by it. An empty string is not: a present field with no value in
/// it is a response built wrongly rather than a response with less in it.
fn optional_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, OAuthError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.is_empty() => Ok(Some(value)),
        _ => Err(OAuthError::InvalidResponse),
    }
}

/// A field the response has to carry as a whole number.
fn required_integer(object: &Map<String, Value>, key: &str) -> Result<i64, OAuthError> {
    object
        .get(key)
        .and_then(Value::as_i64)
        .ok_or(OAuthError::InvalidResponse)
}

/// Wraps a secret the parser has already checked is non-empty.
///
/// The check is [`required_string`]'s and [`optional_string`]'s, so the failure
/// arm is unreachable; it answers rather than panicking because the input is a
/// document from the network.
fn credential(value: &str) -> Result<Credential, OAuthError> {
    Credential::new(value).map_err(|_| OAuthError::InvalidResponse)
}

#[cfg(test)]
mod tests;
