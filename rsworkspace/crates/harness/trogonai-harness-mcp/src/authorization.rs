//! The OAuth exchange an MCP server's refusal starts.
//!
//! Everything here talks to the network. What a document *says* is read in
//! [`crate::auth_metadata`], what a refusal said in [`crate::auth_challenge`],
//! and what a token is filed with in [`crate::credentials`]; this module is the
//! part that goes and asks.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt as _;
use futures_util::future::{Either, select};
use serde::Serialize;
use serde_json::{Map, Value};

use trogonai_harness_host::{
    CancelToken, Clock, Entropy, HttpError, HttpRequest, HttpTransport, Loopback, LoopbackError, LoopbackOpener,
    Method, Redirects, ResponseBody, Timer, UrlOpener,
};
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_text::base64::encode_url_safe_no_pad;
use trogonai_harness_types::{Credential, SecretBytes};

use crate::auth::{self, IssuerMismatch, IssuerMismatchSource};
use crate::auth_challenge::Challenge;
use crate::auth_metadata::{
    AuthorizationMetadata, AuthorizationMetadataOutcome, Capability, MetadataError, ScopeError,
    authorization_metadata_urls, parse_authorization_metadata, parse_resource_metadata,
    protected_resource_metadata_urls, requested_scope,
};
use crate::credentials::{
    AuthorizationResponse, AuthorizationResponseError, AuthorizationResult, ClientConfig, Credentials,
    MAX_DOCUMENT_BYTES, RedirectError, generate_pkce, parse_authorization_redirect, validate_authorization_response,
};
use crate::streamable_http::now_ms;
use crate::uri;

mod constants;
mod workload;
use constants::{ACKNOWLEDGEMENT, CALLBACK_PATH, CANCEL_POLL, DEAD_GRANT_ERRORS};
pub use constants::{AUTOMATED_REDIRECT_URI, INTERACTIVE_CALLBACK_TIMEOUT, REQUEST_TIMEOUT};
pub use workload::{CommandGrantSource, WorkloadGrantRequest, WorkloadGrantSource};

/// Why an OAuth exchange could not be completed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuthorizationError {
    /// A URL the exchange would be sent to is not a URL.
    #[error("that is not a usable OAuth endpoint")]
    Endpoint,
    /// A URL would carry a credential in the clear, or carries one of its own.
    #[error("that OAuth endpoint is not one a credential may be sent to")]
    Insecure,
    /// A URL this client itself would contact is on a host only this machine
    /// or its network can reach.
    #[error("that OAuth endpoint is on an internal address")]
    InternalEndpoint,
    /// The request never completed.
    #[error("the OAuth request failed: {0}")]
    Transport(#[from] HttpError),
    /// A document was larger than a document is allowed to be.
    #[error("the OAuth document is larger than one may be")]
    DocumentTooLarge,
    /// The answer was not the JSON it had to be.
    #[error("the OAuth response is not JSON")]
    ContentType,
    /// Nothing could be read about who authorizes for this resource.
    #[error("the resource publishes nothing about who authorizes for it")]
    ResourceMetadataUnavailable,
    /// Nothing could be read about the authorization server.
    #[error("the authorization server publishes no metadata")]
    AuthorizationMetadataUnavailable,
    /// A metadata document was there and unusable.
    #[error(transparent)]
    Metadata(#[from] MetadataError),
    /// More scope was asked for than one request may carry.
    #[error(transparent)]
    Scope(#[from] ScopeError),
    /// The server names no way of authenticating a client that this one has.
    #[error("the token endpoint supports no authentication method this client has")]
    UnsupportedAuthMethod,
    /// The chosen method needs a client secret and there is none.
    #[error("that token endpoint authentication method needs a client secret")]
    ClientSecretMissing,
    /// The server would not register this client.
    #[error("the authorization server would not register this client")]
    ClientRegistrationFailed,
    /// There is no way to register and no client was configured.
    #[error("there is no way to register a client with this authorization server")]
    ClientRegistrationUnavailable,
    /// The server does not offer the only PKCE method this client uses.
    #[error("the authorization server does not support PKCE with S256")]
    PkceS256Unsupported,
    /// The token endpoint refused the exchange.
    #[error("the token exchange was refused")]
    TokenExchangeFailed,
    /// The token endpoint refused the exchange and said why.
    #[error("the token exchange was refused: {0}")]
    TokenExchangeRefused(TokenEndpointRefusal),
    /// The issuer declared the refresh grant dead, so only a person can get a
    /// new one.
    #[error("the refresh was refused")]
    RefreshRejected,
    /// The token endpoint could not renew right now, which says nothing about
    /// whether the grant is still good.
    #[error("the refresh could not be completed right now")]
    RefreshUnavailable,
    /// A refresh was asked for a credential with nothing to refresh from.
    #[error("the credential carries no refresh token")]
    RefreshTokenMissing,
    /// The revocation endpoint refused.
    #[error("the revocation was refused")]
    RevocationFailed,
    /// The credential names nowhere to revoke it.
    #[error("the credential names no revocation endpoint")]
    RevocationEndpointMissing,
    /// A token response was not one.
    #[error("the token response is not a token response")]
    InvalidTokenResponse,
    /// Some other OAuth response was not usable.
    #[error("the OAuth response is not usable")]
    InvalidResponse,
    /// The authorization endpoint answered with something other than a redirect.
    #[error("the authorization server did not redirect back")]
    RedirectMissing,
    /// What came back to the redirect was not an authorization callback.
    #[error("the authorization callback is not usable")]
    InvalidCallback,
    /// The callback could not be read.
    #[error(transparent)]
    Redirect(#[from] RedirectError),
    /// The callback does not answer the request that was made.
    #[error(transparent)]
    Response(#[from] AuthorizationResponseError),
    /// The host would not open a browser.
    #[error("no browser could be opened for the authorization request")]
    BrowserNotOpened,
    /// The socket the browser was to come back to could not do its part.
    #[error("the authorization callback failed: {0}")]
    Callback(LoopbackError),
    /// The caller stopped waiting.
    #[error("the authorization was cancelled")]
    Cancelled,
    /// The exchange ran out of time.
    #[error("the OAuth request ran out of time")]
    TimedOut,

    /// The issuer does not accept the RFC 7523 JWT-bearer grant.
    #[error("the authorization server does not accept a workload authorization grant")]
    JwtBearerUnsupported,

    /// No workload authorization grant could be had.
    #[error("no workload authorization grant could be had: {0}")]
    WorkloadGrantUnavailable(String),
}

/// Why a token endpoint refused, in its own words (RFC 6749 section 5.2).
///
/// Some issuers, such as Slack, answer `200` with one, so it is read whatever
/// the status. Both parts are escaped for a terminal, since they are shown to
/// the person signing in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenEndpointRefusal {
    code: TerminalSafe,
    description: Option<TerminalSafe>,
}

impl TokenEndpointRefusal {
    const MAX_CODE_BYTES: usize = 128;
    const MAX_DESCRIPTION_BYTES: usize = 512;

    fn from_body(body: &[u8]) -> Option<Self> {
        let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(body) else {
            return None;
        };
        let code = object.get("error").and_then(Value::as_str)?;
        Some(Self {
            code: TerminalSafe::encode(code.as_bytes(), Self::MAX_CODE_BYTES),
            description: object
                .get("error_description")
                .and_then(Value::as_str)
                .map(|text| TerminalSafe::encode(text.as_bytes(), Self::MAX_DESCRIPTION_BYTES)),
        })
    }

    /// The error code the endpoint named.
    #[must_use]
    pub fn code(&self) -> &str {
        self.code.as_str()
    }

    /// What the endpoint said about it, when it said anything.
    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_ref().map(TerminalSafe::as_str)
    }
}

impl std::fmt::Display for TokenEndpointRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.description() {
            Some(description) => write!(formatter, "{}: {description}", self.code()),
            None => formatter.write_str(self.code()),
        }
    }
}

/// Whether an access token of this type can be sent as a Bearer token, which
/// is how MCP sends every one. A type bound to a key (DPoP, RFC 9449; PoP;
/// MAC) or one that is not an access token at all (`N_A`, RFC 8693) cannot;
/// any other, such as Slack's `user`, can.
fn sendable_as_bearer(token_type: &str) -> bool {
    !["dpop", "pop", "mac", "n_a"]
        .iter()
        .any(|bound| token_type.eq_ignore_ascii_case(bound))
}

/// How long a refresh may take, and what ends it early.
///
/// One token merges them at the other end instead: whoever holds it decides what cancels it.
#[derive(Debug)]
pub struct RefreshControl<'run> {
    /// How long from now the refresh has to finish.
    pub budget: Duration,
    /// The token whose cancellation ends the refresh.
    pub cancel: &'run CancelToken,
}

/// What one authorization run is for.
#[derive(Debug)]
pub struct AuthorizationOptions<'run> {
    /// The MCP server being authorized for.
    pub endpoint: &'run str,
    /// What that server's refusal said about authenticating.
    pub challenge: &'run Challenge,
    /// What the person configured about this client.
    pub config: &'run ClientConfig,
    /// The scope a credential already held for this server carried.
    pub previous_scope: Option<&'run str>,
}

/// Whatever carries an authorization request to wherever it gets granted.
///
/// One implementation asks the authorization server directly and reads the
/// redirect it answers with; another opens a browser and waits for the person.
/// Both hand back the same thing, which is why the exchange around them is
/// written once.
#[async_trait]
pub trait AuthorizationRequest: Send + Sync {
    /// Carries the request at `authorization_url` and answers with what came
    /// back to `redirect_uri`.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError`] when the request could not be carried, when what
    /// came back was not an authorization callback, or when the person or the
    /// runtime gave up.
    async fn ask(
        &self,
        authorization_url: &str,
        redirect_uri: &str,
    ) -> Result<AuthorizationResponse, AuthorizationError>;
}

/// What came back from an OAuth endpoint.
///
/// The body and the location are secrets: a token response carries a token, and
/// an authorization redirect carries the code that becomes one.
struct OAuthResponse {
    status: u16,
    body: SecretBytes,
    location: Option<SecretBytes>,
    content_type: Option<String>,
}

impl OAuthResponse {
    fn is_ok(&self) -> bool {
        self.status == 200
    }

    /// Whether the issuer said the grant or client is dead for good. A server
    /// error or a rate limit says nothing about the grant, so it can be retried.
    fn rejects_grant(&self) -> bool {
        if self.status != 200 && !(400..500).contains(&self.status) || self.status == 429 {
            return false;
        }
        serde_json::from_slice::<Value>(self.body.expose()).is_ok_and(|value| {
            value
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|code| DEAD_GRANT_ERRORS.contains(&code))
        })
    }

    /// Whether the body is a JSON object that says `error` or `ok: false`, which
    /// some issuers do under a success status.
    fn names_an_error(&self) -> bool {
        serde_json::from_slice::<Value>(self.body.expose())
            .is_ok_and(|value| value.get("error").is_some() || value.get("ok") == Some(&Value::Bool(false)))
    }

    fn is_redirect(&self) -> bool {
        (300..400).contains(&self.status)
    }

    /// Refuses a body that did not come back as JSON.
    fn json(&self) -> Result<Map<String, Value>, AuthorizationError> {
        let content_type = self.content_type.as_deref().ok_or(AuthorizationError::ContentType)?;
        let media = content_type
            .split(';')
            .next()
            .unwrap_or(content_type)
            .trim_matches([' ', '\t']);
        if !media.eq_ignore_ascii_case("application/json") {
            return Err(AuthorizationError::ContentType);
        }
        match serde_json::from_slice(self.body.expose()) {
            Ok(Value::Object(object)) => Ok(object),
            _ => Err(AuthorizationError::InvalidResponse),
        }
    }
}

/// What one OAuth request carries beyond the URL it goes to.
enum Payload<'body> {
    /// Nothing, which is every `GET`.
    Empty,
    /// A client registration document.
    Registration(&'body str),
    /// An encoded form, with whatever client authentication goes in a header.
    Form {
        body: &'body SecretBytes,
        authorization: Option<&'body Credential>,
    },
}

/// The pieces one OAuth request needs from the machine it runs on.
#[derive(Clone, Copy)]
struct Wire<'run> {
    http: &'run dyn HttpTransport,
    timer: &'run dyn Timer,
    cancel: &'run CancelToken,
}

impl Wire<'_> {
    /// Sends one request, and gives it up when it outlives [`REQUEST_TIMEOUT`].
    async fn send(
        &self,
        method: Method,
        url: &str,
        payload: &Payload<'_>,
        redirects: Redirects,
    ) -> Result<OAuthResponse, AuthorizationError> {
        validate_request_url(url)?;
        let mut request = HttpRequest {
            method,
            url: url.to_owned(),
            headers: std::collections::BTreeMap::new(),
            body: None,
            redirects,
        };
        match payload {
            Payload::Empty => {}
            Payload::Registration(document) => {
                request = request.header("content-type", "application/json");
                request.body = Some(document.as_bytes().to_vec().into());
            }
            Payload::Form { body, authorization } => {
                request = request.header("content-type", "application/x-www-form-urlencoded");
                if let Some(value) = authorization {
                    request = request.header("authorization", value.expose());
                }
                request.body = Some(body.expose().to_vec().into());
            }
        }

        within(self.timer, REQUEST_TIMEOUT, self.cancel, async {
            let response = self.http.send(request).await?;
            let location = response
                .headers
                .get("location")
                .map(|value| SecretBytes::from_text(value));
            let content_type = response.headers.get("content-type").cloned();
            let body = read_body(response.body).await?;
            Ok(OAuthResponse {
                status: response.status,
                body,
                location,
                content_type,
            })
        })
        .await?
    }
}

/// Reads a whole response body, refusing one over [`MAX_DOCUMENT_BYTES`].
async fn read_body(mut body: ResponseBody) -> Result<SecretBytes, AuthorizationError> {
    let mut out = SecretBytes::empty();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if out.len() + chunk.len() > MAX_DOCUMENT_BYTES {
            return Err(AuthorizationError::DocumentTooLarge);
        }
        out.push_bytes(&chunk);
    }
    Ok(out)
}

/// Runs `work` against a budget the caller can also end early.
async fn within<T>(
    timer: &dyn Timer,
    budget: Duration,
    cancel: &CancelToken,
    work: impl Future<Output = T>,
) -> Result<T, AuthorizationError> {
    if cancel.is_cancelled() {
        return Err(AuthorizationError::Cancelled);
    }
    let work = pin!(work);
    let watchdog = pin!(watchdog(timer, budget, cancel));
    match select(work, watchdog).await {
        Either::Left((value, _)) => Ok(value),
        Either::Right((ended, _)) => Err(ended),
    }
}

/// Waits for whichever ends the wait: the caller giving up, or the budget.
async fn watchdog(timer: &dyn Timer, budget: Duration, cancel: &CancelToken) -> AuthorizationError {
    let mut waited = Duration::ZERO;
    while waited < budget {
        if cancel.is_cancelled() {
            return AuthorizationError::Cancelled;
        }
        let step = CANCEL_POLL.min(budget - waited);
        timer.sleep(step).await;
        waited += step;
    }
    if cancel.is_cancelled() {
        AuthorizationError::Cancelled
    } else {
        AuthorizationError::TimedOut
    }
}

/// Refuses a URL an OAuth request may not be sent to.
fn validate_request_url(url: &str) -> Result<(), AuthorizationError> {
    let parsed = uri::parse(url).map_err(|_| AuthorizationError::Endpoint)?;
    if !auth::is_secure_or_loopback(&parsed)
        || parsed.user.is_some()
        || parsed.password.is_some()
        || parsed.fragment.is_some()
    {
        return Err(AuthorizationError::Insecure);
    }
    Ok(())
}

/// Refuses a URL a credential for `resource` may not be sent to.
///
/// Plain `http` is allowed only back to loopback, and only when the server being
/// authorized for is itself on this machine: an authorization server reached in
/// the clear can only be one nothing else can see.
fn validate_oauth_url_for_resource(candidate: &str, resource: &str) -> Result<(), AuthorizationError> {
    let parsed = uri::parse(candidate).map_err(|_| AuthorizationError::Endpoint)?;
    if parsed.user.is_some() || parsed.password.is_some() || parsed.fragment.is_some() {
        return Err(AuthorizationError::Insecure);
    }
    if parsed.scheme.eq_ignore_ascii_case("https") {
        return Ok(());
    }
    let resource_uri = uri::parse(resource).map_err(|_| AuthorizationError::Endpoint)?;
    if auth::is_loopback_uri(&parsed) && auth::is_loopback_host(&resource_uri) {
        return Ok(());
    }
    Err(AuthorizationError::Insecure)
}

/// Refuses a URL this client itself would contact for `resource`.
///
/// An internal host is allowed only when the server being authorized for is on
/// this machine too, and then only for another host on this machine.
fn validate_contacted_url(candidate: &str, resource: &str) -> Result<(), AuthorizationError> {
    validate_oauth_url_for_resource(candidate, resource)?;
    let parsed = uri::parse(candidate).map_err(|_| AuthorizationError::Endpoint)?;
    if !auth::is_internal_host(&parsed) {
        return Ok(());
    }
    let resource_uri = uri::parse(resource).map_err(|_| AuthorizationError::InternalEndpoint)?;
    if auth::is_loopback_address(&resource_uri) && auth::is_loopback_address(&parsed) {
        return Ok(());
    }
    Err(AuthorizationError::InternalEndpoint)
}

/// Refuses metadata naming any URL a credential for `resource` may not reach.
///
/// The authorization endpoint is only ever opened by the person's browser, so it
/// is held to the credential rule alone.
fn validate_authorization_metadata_urls(
    metadata: &AuthorizationMetadata,
    resource: &str,
) -> Result<(), AuthorizationError> {
    if let Some(url) = metadata.authorization_endpoint.as_deref() {
        validate_oauth_url_for_resource(url, resource)?;
    }
    validate_contacted_url(&metadata.token_endpoint, resource)?;
    for url in [
        metadata.registration_endpoint.as_deref(),
        metadata.revocation_endpoint.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        validate_contacted_url(url, resource)?;
    }
    Ok(())
}

/// A form body being built, one field at a time.
///
/// Owns [`SecretBytes`] because most of what goes in one is a secret: an
/// authorization code, a refresh token, a client secret.
#[derive(Debug, Default)]
struct Form {
    out: SecretBytes,
    first: bool,
}

impl Form {
    /// An empty form.
    fn new() -> Self {
        Self {
            out: SecretBytes::empty(),
            first: true,
        }
    }

    /// A form appended to text that is already there, such as a URL.
    fn after(prefix: &str) -> Self {
        let mut out = SecretBytes::empty();
        out.push_text(prefix);
        Self { out, first: true }
    }

    /// Adds one field.
    fn append(&mut self, key: &str, value: &[u8]) {
        if !self.first {
            self.out.push(b'&');
        }
        self.first = false;
        percent_encode(&mut self.out, key.as_bytes());
        self.out.push(b'=');
        percent_encode(&mut self.out, value);
    }

    /// Adds one field whose value is text.
    fn append_text(&mut self, key: &str, value: &str) {
        self.append(key, value.as_bytes());
    }

    fn body(&self) -> &SecretBytes {
        &self.out
    }

    fn into_bytes(self) -> SecretBytes {
        self.out
    }
}

/// Writes `value` with everything a form or a query may not carry escaped.
fn percent_encode(out: &mut SecretBytes, value: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in value {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte);
        } else {
            out.push(b'%');
            out.push(HEX[usize::from(byte >> 4)]);
            out.push(HEX[usize::from(byte & 0x0f)]);
        }
    }
}

/// Base64 with the standard alphabet and padding, which is what a `Basic`
/// authorization header is spelled in.
fn base64_standard(out: &mut SecretBytes, bytes: &[u8]) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let mut block = 0_u32;
        for (index, byte) in chunk.iter().enumerate() {
            block |= u32::from(*byte) << (16 - 8 * index);
        }
        for index in 0..chunk.len() + 1 {
            out.push(ALPHABET[((block >> (18 - 6 * index)) & 0x3f) as usize]);
        }
        for _ in chunk.len()..3 {
            out.push(b'=');
        }
    }
}

/// A string field a response has to carry, read as a secret.
fn required_secret(object: &Map<String, Value>, key: &str) -> Result<Credential, AuthorizationError> {
    let text = object
        .get(key)
        .and_then(Value::as_str)
        .ok_or(AuthorizationError::InvalidResponse)?;
    Credential::new(text).map_err(|_| AuthorizationError::InvalidResponse)
}

/// An access token, which goes into an `Authorization` header and so has to be
/// printable ASCII (RFC 6749 appendix A.12).
fn access_token(object: &Map<String, Value>) -> Result<Credential, AuthorizationError> {
    let token = required_secret(object, "access_token")?;
    if !token.expose().bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
        return Err(AuthorizationError::InvalidResponse);
    }
    Ok(token)
}

/// A refresh token, which may carry anything but control bytes.
fn renewal_token(object: &Map<String, Value>) -> Result<Option<Credential>, AuthorizationError> {
    let token = optional_secret(object, "refresh_token")?;
    if token
        .as_ref()
        .is_some_and(|token| token.expose().bytes().any(|byte| byte < 0x20 || byte == 0x7f))
    {
        return Err(AuthorizationError::InvalidResponse);
    }
    Ok(token)
}

/// A string field a response may carry, read as a secret.
fn optional_secret(object: &Map<String, Value>, key: &str) -> Result<Option<Credential>, AuthorizationError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if !text.is_empty() => Credential::new(text)
            .map(Some)
            .map_err(|_| AuthorizationError::InvalidResponse),
        Some(_) => Err(AuthorizationError::InvalidResponse),
    }
}

/// A string field a response may carry.
fn optional_text(object: &Map<String, Value>, key: &str) -> Result<Option<String>, AuthorizationError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(AuthorizationError::InvalidResponse),
    }
}

/// A string field a response may carry, with what it means when it does not.
fn optional_text_or(object: &Map<String, Value>, key: &str, fallback: &str) -> Result<String, AuthorizationError> {
    Ok(optional_text(object, key)?.unwrap_or_else(|| fallback.to_owned()))
}

/// When a token response says its token stops being good.
///
/// A response that says nothing means a token that does not expire on its own,
/// and a lifetime too long to name is the same thing.
fn token_expires_at(object: &Map<String, Value>, now_ms: i64) -> Result<i64, AuthorizationError> {
    let Some(value) = object.get("expires_in") else {
        return Ok(i64::MAX);
    };
    let seconds = value
        .as_i64()
        .filter(|seconds| *seconds >= 0)
        .ok_or(AuthorizationError::InvalidTokenResponse)?;
    Ok(seconds
        .checked_mul(1000)
        .and_then(|millis| now_ms.checked_add(millis))
        .unwrap_or(i64::MAX))
}

/// Which client the exchange runs as, and how it proves it.
#[derive(Debug)]
struct ClientRegistration {
    client_id: String,
    client_secret: Option<Credential>,
    token_endpoint_auth_method: String,
}

/// What a token endpoint handed back.
#[derive(Debug)]
struct TokenGrant {
    client_id: Option<String>,
    client_secret: Option<Credential>,
    access_token: Credential,
    refresh_token: Option<Credential>,
    scope: String,
    token_type: String,
    token_endpoint_auth_method: String,
    expires_at_ms: i64,
}

impl TokenGrant {
    /// The credential this grant is filed as, for `resource` reached at
    /// `endpoint` and issued by the server `metadata` describes.
    ///
    /// Every way of getting a token ends here, so a credential records the
    /// same things whichever flow produced it.
    fn into_credentials(self, endpoint: String, resource: String, metadata: AuthorizationMetadata) -> Credentials {
        Credentials {
            endpoint,
            resource,
            issuer: metadata.issuer,
            client_id: self.client_id,
            client_secret: self.client_secret,
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            scope: self.scope,
            token_type: self.token_type,
            token_endpoint_auth_method: self.token_endpoint_auth_method,
            expires_at_ms: self.expires_at_ms,
            authorization_endpoint: metadata.authorization_endpoint,
            token_endpoint: metadata.token_endpoint,
            revocation_endpoint: metadata.revocation_endpoint,
        }
    }
}

/// Everything one authorization-code exchange needs.
struct CodeExchange<'run> {
    metadata: &'run AuthorizationMetadata,
    registration: &'run ClientRegistration,
    code: &'run SecretBytes,
    verifier: &'run SecretBytes,
    redirect_uri: &'run str,
    resource: &'run str,
    scope: Option<&'run str>,
}

/// Everything the URL a person is sent to has to say.
struct AuthorizationUrl<'run> {
    endpoint: &'run str,
    client_id: &'run str,
    redirect_uri: &'run str,
    resource: &'run str,
    state: &'run str,
    code_challenge: &'run str,
    scope: Option<&'run str>,
}

/// Puts the client's name and secret wherever the chosen method wants them.
///
/// Two of the three methods finish the form, and one produces a header, which
/// is why building the authentication and finishing the form are one step.
fn authenticate_client(
    form: &mut Form,
    method: &str,
    client_id: Option<&str>,
    client_secret: Option<&Credential>,
) -> Result<Option<Credential>, AuthorizationError> {
    if method == "none" {
        // A token traded for a workload grant names no client, and none is sent.
        if let Some(client_id) = client_id {
            form.append_text("client_id", client_id);
        }
        return Ok(None);
    }
    let client_id = client_id.ok_or(AuthorizationError::ClientSecretMissing)?;
    match method {
        "client_secret_post" => {
            let secret = client_secret.ok_or(AuthorizationError::ClientSecretMissing)?;
            form.append_text("client_id", client_id);
            form.append("client_secret", secret.expose().as_bytes());
            Ok(None)
        }
        "client_secret_basic" => {
            let secret = client_secret.ok_or(AuthorizationError::ClientSecretMissing)?;
            let mut pair = SecretBytes::empty();
            percent_encode(&mut pair, client_id.as_bytes());
            pair.push(b':');
            percent_encode(&mut pair, secret.expose().as_bytes());
            let mut header = SecretBytes::from_text("Basic ");
            base64_standard(&mut header, pair.expose());
            Credential::new(header.expose_text())
                .map(Some)
                .map_err(|_| AuthorizationError::ClientSecretMissing)
        }
        _ => Err(AuthorizationError::UnsupportedAuthMethod),
    }
}

/// The strongest client authentication both sides can do.
///
/// A secret is used when there is one and the server takes it. Otherwise the
/// client authenticates with nothing, which is what a public client registered
/// through this flow has.
fn token_endpoint_auth_method(
    metadata: &AuthorizationMetadata,
    has_secret: bool,
) -> Result<&'static str, AuthorizationError> {
    if has_secret && metadata.supports(Capability::ClientSecretBasic) {
        return Ok("client_secret_basic");
    }
    if has_secret && metadata.supports(Capability::ClientSecretPost) {
        return Ok("client_secret_post");
    }
    if metadata.supports(Capability::NoClientAuthentication) {
        return Ok("none");
    }
    if metadata.supports(Capability::ClientSecretBasic) {
        return Ok("client_secret_basic");
    }
    if metadata.supports(Capability::ClientSecretPost) {
        return Ok("client_secret_post");
    }
    Err(AuthorizationError::UnsupportedAuthMethod)
}

/// The URL the person, or the automated run, is sent to.
fn build_authorization_url(url: &AuthorizationUrl<'_>) -> SecretBytes {
    let separator = if url.endpoint.contains('?') { '&' } else { '?' };
    let mut form = Form::after(url.endpoint);
    form.out.push(separator as u8);
    form.append_text("response_type", "code");
    form.append_text("client_id", url.client_id);
    form.append_text("redirect_uri", url.redirect_uri);
    form.append_text("resource", url.resource);
    form.append_text("state", url.state);
    form.append_text("code_challenge", url.code_challenge);
    form.append_text("code_challenge_method", "S256");
    if let Some(scope) = url.scope {
        form.append_text("scope", scope);
    }
    form.into_bytes()
}

/// Refuses a redirect that does not lead back where this client is listening.
fn validate_redirect_target(location: &str, redirect_uri: &str) -> Result<(), AuthorizationError> {
    let end = location
        .find('?')
        .or_else(|| location.find('#'))
        .unwrap_or(location.len());
    if &location[..end] != redirect_uri {
        return Err(AuthorizationError::InvalidCallback);
    }
    Ok(())
}

/// Reads what the resource server publishes about who authorizes for it.
///
/// A URL named in the refusal is asked once and its failure is a failure. The
/// well-known URLs are guesses, so a failure at one moves on to the next.
async fn discover_resource_metadata(
    wire: Wire<'_>,
    resource: &str,
    challenged_url: Option<&str>,
) -> Result<crate::auth_metadata::ResourceMetadata, AuthorizationError> {
    if let Some(url) = challenged_url {
        validate_oauth_url_for_resource(url, resource)?;
        let response = wire
            .send(Method::Get, url, &Payload::Empty, Redirects::Returned)
            .await?;
        if !response.is_ok() {
            return Err(AuthorizationError::ResourceMetadataUnavailable);
        }
        let _ = response.json()?;
        return Ok(parse_resource_metadata(response.body.expose(), resource)?);
    }

    for url in protected_resource_metadata_urls(resource)? {
        let Ok(response) = wire.send(Method::Get, &url, &Payload::Empty, Redirects::Returned).await else {
            continue;
        };
        if !response.is_ok() {
            continue;
        }
        let _ = response.json()?;
        return Ok(parse_resource_metadata(response.body.expose(), resource)?);
    }
    Err(AuthorizationError::ResourceMetadataUnavailable)
}

/// What discovery found for one authorization: whom to ask, and for what.
struct Discovered {
    /// The canonical spelling of the endpoint the credential is filed under.
    endpoint: String,
    /// The resource the token is requested for, as its metadata names it.
    resource: String,
    /// The resource's protected-resource metadata.
    prm: crate::auth_metadata::ResourceMetadata,
    /// The authorization server's metadata, already checked against `resource`.
    metadata: Box<AuthorizationMetadata>,
}

/// How discovery ended.
enum Discovery {
    Found(Box<Discovered>),
    IssuerMismatch(IssuerMismatch),
}

/// Walks protected-resource metadata to the authorization server and reads
/// its metadata: the part every way of authorizing shares.
async fn discover(
    wire: Wire<'_>,
    options: &AuthorizationOptions<'_>,
    cancel: &CancelToken,
) -> Result<Discovery, AuthorizationError> {
    still_wanted(cancel)?;
    let endpoint = auth::canonical_resource(options.endpoint).map_err(|_| AuthorizationError::Endpoint)?;
    let resource = match options.config.resource.as_deref() {
        Some(configured) => auth::canonical_resource(configured).map_err(|_| AuthorizationError::Endpoint)?,
        None => endpoint.clone(),
    };
    let prm = discover_resource_metadata(wire, &resource, options.challenge.resource_metadata.as_deref()).await?;
    still_wanted(cancel)?;
    let resource = prm.resource.clone();
    let issuer = match options.config.issuer.as_deref() {
        Some(configured) => configured,
        None => prm
            .authorization_servers
            .first()
            .ok_or(AuthorizationError::ResourceMetadataUnavailable)?,
    };
    validate_contacted_url(issuer, &resource)?;
    let metadata = match discover_authorization_metadata(wire, issuer).await? {
        AuthorizationMetadataOutcome::Metadata(metadata) => metadata,
        AuthorizationMetadataOutcome::IssuerMismatch(mismatch) => return Ok(Discovery::IssuerMismatch(mismatch)),
    };
    still_wanted(cancel)?;
    validate_authorization_metadata_urls(&metadata, &resource)?;
    Ok(Discovery::Found(Box::new(Discovered {
        endpoint,
        resource,
        prm,
        metadata,
    })))
}

/// Reads a token endpoint's answer: a refusal, or the fields every grant
/// returns.
fn read_token_response(response: &OAuthResponse) -> Result<(Map<String, Value>, String), AuthorizationError> {
    if let Some(refusal) = TokenEndpointRefusal::from_body(response.body.expose()) {
        return Err(AuthorizationError::TokenExchangeRefused(refusal));
    }
    if !response.is_ok() {
        return Err(AuthorizationError::TokenExchangeFailed);
    }
    let object = response.json()?;
    let token_type = optional_text_or(&object, "token_type", "Bearer")?;
    if !sendable_as_bearer(&token_type) {
        return Err(AuthorizationError::InvalidTokenResponse);
    }
    Ok((object, token_type))
}

/// Reads what the authorization server publishes about itself.
async fn discover_authorization_metadata(
    wire: Wire<'_>,
    issuer: &str,
) -> Result<AuthorizationMetadataOutcome, AuthorizationError> {
    for url in authorization_metadata_urls(issuer)? {
        let Ok(response) = wire.send(Method::Get, &url, &Payload::Empty, Redirects::Returned).await else {
            continue;
        };
        if !response.is_ok() {
            continue;
        }
        if response.json().is_err() {
            continue;
        }
        return Ok(parse_authorization_metadata(response.body.expose(), issuer)?);
    }
    Err(AuthorizationError::AuthorizationMetadataUnavailable)
}

/// The client registration request, with its keys in the order they are sent.
#[derive(Serialize)]
struct RegistrationDocument<'a> {
    client_name: &'static str,
    application_type: &'static str,
    redirect_uris: [&'a str; 1],
    response_types: [&'static str; 1],
    grant_types: Vec<&'static str>,
    token_endpoint_auth_method: &'a str,
}

/// Settles which client the exchange runs as.
///
/// A configured client is used as configured. A server that reads a client's
/// metadata from a URL is given the URL. Otherwise the client registers itself,
/// which is the only path that puts anything on the network.
async fn resolve_client_registration(
    wire: Wire<'_>,
    metadata: &AuthorizationMetadata,
    resource: &str,
    config: &ClientConfig,
    redirect_uri: &str,
) -> Result<ClientRegistration, AuthorizationError> {
    if let Some(client_id) = config.client_id.as_deref() {
        let method = token_endpoint_auth_method(metadata, config.client_secret.is_some())?;
        return Ok(ClientRegistration {
            client_id: client_id.to_owned(),
            client_secret: config.client_secret.clone(),
            token_endpoint_auth_method: method.to_owned(),
        });
    }
    if metadata.client_id_metadata_document_supported
        && let Some(url) = config.client_metadata_url.as_deref()
    {
        validate_oauth_url_for_resource(url, resource)?;
        return Ok(ClientRegistration {
            client_id: url.to_owned(),
            client_secret: None,
            token_endpoint_auth_method: token_endpoint_auth_method(metadata, false)?.to_owned(),
        });
    }

    let registration_endpoint = metadata
        .registration_endpoint
        .as_deref()
        .ok_or(AuthorizationError::ClientRegistrationUnavailable)?;
    let method = token_endpoint_auth_method(metadata, false)?;
    let mut grant_types = vec!["authorization_code"];
    if metadata.supports(Capability::RefreshToken) {
        grant_types.push("refresh_token");
    }
    let document = serde_json::to_string(&RegistrationDocument {
        client_name: "trogonai",
        application_type: "native",
        redirect_uris: [redirect_uri],
        response_types: ["code"],
        grant_types,
        token_endpoint_auth_method: method,
    })
    .map_err(|_| AuthorizationError::ClientRegistrationFailed)?;

    let response = wire
        .send(
            Method::Post,
            registration_endpoint,
            &Payload::Registration(&document),
            Redirects::Returned,
        )
        .await?;
    if !response.is_ok() && response.status != 201 {
        return Err(AuthorizationError::ClientRegistrationFailed);
    }
    let object = response.json()?;
    let client_id = required_secret(&object, "client_id")?;
    Ok(ClientRegistration {
        client_id: client_id.expose().to_owned(),
        client_secret: optional_secret(&object, "client_secret")?,
        token_endpoint_auth_method: optional_text(&object, "token_endpoint_auth_method")?
            .filter(|returned| !returned.is_empty())
            .unwrap_or_else(|| method.to_owned()),
    })
}

/// Turns the code the person granted into a token.
async fn exchange_authorization_code(
    wire: Wire<'_>,
    clock: &dyn Clock,
    exchange: &CodeExchange<'_>,
) -> Result<TokenGrant, AuthorizationError> {
    let mut form = Form::new();
    form.append_text("grant_type", "authorization_code");
    form.append("code", exchange.code.expose());
    form.append_text("redirect_uri", exchange.redirect_uri);
    form.append("code_verifier", exchange.verifier.expose());
    form.append_text("resource", exchange.resource);
    let authorization = authenticate_client(
        &mut form,
        &exchange.registration.token_endpoint_auth_method,
        Some(&exchange.registration.client_id),
        exchange.registration.client_secret.as_ref(),
    )?;

    let response = wire
        .send(
            Method::Post,
            &exchange.metadata.token_endpoint,
            &Payload::Form {
                body: form.body(),
                authorization: authorization.as_ref(),
            },
            Redirects::Returned,
        )
        .await?;
    let (object, token_type) = read_token_response(&response)?;
    Ok(TokenGrant {
        client_id: Some(exchange.registration.client_id.clone()),
        client_secret: exchange.registration.client_secret.clone(),
        access_token: access_token(&object)?,
        refresh_token: renewal_token(&object)?,
        scope: optional_text_or(&object, "scope", exchange.scope.unwrap_or(""))?,
        token_type,
        token_endpoint_auth_method: exchange.registration.token_endpoint_auth_method.clone(),
        expires_at_ms: token_expires_at(&object, now_ms(clock))?,
    })
}

/// Tells the issuer one token is no longer wanted.
async fn revoke_token(
    wire: Wire<'_>,
    credentials: &Credentials,
    endpoint: &str,
    token: &Credential,
    hint: &str,
) -> Result<(), AuthorizationError> {
    validate_contacted_url(endpoint, &credentials.resource)?;
    let mut form = Form::new();
    form.append("token", token.expose().as_bytes());
    form.append_text("token_type_hint", hint);
    let authorization = authenticate_client(
        &mut form,
        &credentials.token_endpoint_auth_method,
        credentials.client_id.as_deref(),
        credentials.client_secret.as_ref(),
    )?;
    let response = wire
        .send(
            Method::Post,
            endpoint,
            &Payload::Form {
                body: form.body(),
                authorization: authorization.as_ref(),
            },
            Redirects::Returned,
        )
        .await?;
    if response.is_ok() {
        Ok(())
    } else {
        Err(AuthorizationError::RevocationFailed)
    }
}

/// An authorization request answered by reading the redirect it produces.
///
/// Nothing is opened and nobody is asked: the request goes to the authorization
/// endpoint directly and the grant is whatever it redirects to. That only works
/// against a server that grants without a person, which is what an automated
/// run means.
pub struct AutomatedAuthorization<'run> {
    wire: Wire<'run>,
}

#[async_trait]
impl AuthorizationRequest for AutomatedAuthorization<'_> {
    async fn ask(
        &self,
        authorization_url: &str,
        redirect_uri: &str,
    ) -> Result<AuthorizationResponse, AuthorizationError> {
        let response = self
            .wire
            .send(Method::Get, authorization_url, &Payload::Empty, Redirects::Returned)
            .await?;
        if !response.is_redirect() {
            return Err(AuthorizationError::RedirectMissing);
        }
        let location = response.location.as_ref().ok_or(AuthorizationError::RedirectMissing)?;
        validate_redirect_target(location.expose_text(), redirect_uri)?;
        Ok(parse_authorization_redirect(location.expose_text())?)
    }
}

/// An authorization request answered by a person in a browser.
///
/// The browser is opened at the authorization endpoint and the grant comes back
/// to a socket held open on this machine, which is why the redirect URI names a
/// port that was not known until the socket was bound.
pub struct InteractiveAuthorization<'run> {
    opener: &'run dyn UrlOpener,
    socket: &'run dyn Loopback,
    cancel: &'run CancelToken,
}

#[async_trait]
impl AuthorizationRequest for InteractiveAuthorization<'_> {
    async fn ask(
        &self,
        authorization_url: &str,
        _redirect_uri: &str,
    ) -> Result<AuthorizationResponse, AuthorizationError> {
        still_wanted(self.cancel)?;
        if let Some(state) = authorization_state(authorization_url) {
            self.socket.expect_state(&state);
        }
        if !self.opener.open(authorization_url).await {
            return Err(AuthorizationError::BrowserNotOpened);
        }
        let target = self
            .socket
            .catch(INTERACTIVE_CALLBACK_TIMEOUT, self.cancel)
            .await
            .map_err(caught_nothing)?;
        Ok(parse_authorization_redirect(&target)?)
    }
}

/// The state this client appended to an authorization URL, last so that a
/// query the endpoint already carried cannot stand in for it.
fn authorization_state(authorization_url: &str) -> Option<String> {
    let query = authorization_url.split_once('?')?.1;
    query
        .split('&')
        .filter_map(|pair| pair.strip_prefix("state="))
        .next_back()
        .map(str::to_owned)
}

/// Where the browser is sent back to once the grant has been made.
///
/// A pinned port is one an app registration names, and registrations name it
/// under `localhost`, so the redirect has to be spelled the way it was
/// registered. Otherwise the socket's own address is the only one anybody knows.
fn interactive_redirect_uri(pinned: Option<u16>, bound: u16) -> String {
    match pinned {
        Some(port) => format!("http://localhost:{port}{CALLBACK_PATH}"),
        None => format!("http://127.0.0.1:{bound}{CALLBACK_PATH}"),
    }
}

/// What a socket that caught no redirect means to the exchange around it.
///
/// A caller that gave up gets the same answer here as anywhere else in the
/// exchange, because where the giving up was noticed is not something a caller
/// asked about.
fn caught_nothing(error: LoopbackError) -> AuthorizationError {
    match error {
        LoopbackError::Cancelled => AuthorizationError::Cancelled,
        other => AuthorizationError::Callback(other),
    }
}

/// What an OAuth exchange needs from the machine it runs on.
///
/// Handing the four seams over once means a test can fix the clock, script the network, and pin
/// the entropy, which is what makes the exchange assertable at all.
#[derive(Clone)]
pub struct Authorizer {
    http: Arc<dyn HttpTransport>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: Arc<dyn Entropy>,
    /// Where a workload authorization grant comes from; without one, none
    /// can be had.
    workload_grants: Option<Arc<dyn WorkloadGrantSource>>,
}

impl std::fmt::Debug for Authorizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authorizer").finish_non_exhaustive()
    }
}

impl Authorizer {
    /// An authorizer that reaches the network through `http`.
    #[must_use]
    pub fn new(
        http: Arc<dyn HttpTransport>,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        entropy: Arc<dyn Entropy>,
    ) -> Self {
        Self {
            http,
            clock,
            timer,
            entropy,
            workload_grants: None,
        }
    }

    /// The same authorizer, getting workload authorization grants from
    /// `source`.
    #[must_use]
    pub fn with_workload_grant_source(mut self, source: Arc<dyn WorkloadGrantSource>) -> Self {
        self.workload_grants = Some(source);
        self
    }

    /// A request that reads the grant out of the redirect, asking nobody.
    #[must_use]
    pub fn automated<'run>(&'run self, cancel: &'run CancelToken) -> AutomatedAuthorization<'run> {
        AutomatedAuthorization {
            wire: self.wire(cancel),
        }
    }

    /// Authorizes against `endpoint` without a person in the loop.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError`] for every way the exchange can fail to produce a
    /// credential.
    pub async fn authorize_automated(
        &self,
        options: &AuthorizationOptions<'_>,
        cancel: &CancelToken,
    ) -> Result<AuthorizationResult, AuthorizationError> {
        let asking = self.automated(cancel);
        self.authorize(options, AUTOMATED_REDIRECT_URI, &asking, cancel).await
    }

    /// Authorizes against `endpoint` by sending a person to their browser.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError::Callback`] when no socket could be opened or
    /// nothing arrived on it, [`AuthorizationError::BrowserNotOpened`] when the
    /// host would not open one, and otherwise whatever the exchange itself
    /// refuses.
    pub async fn authorize_interactive(
        &self,
        options: &AuthorizationOptions<'_>,
        opener: &dyn UrlOpener,
        loopback: &dyn LoopbackOpener,
        cancel: &CancelToken,
    ) -> Result<AuthorizationResult, AuthorizationError> {
        let pinned = options.config.callback_port;
        let socket = loopback
            .open_at(pinned, CALLBACK_PATH, ACKNOWLEDGEMENT)
            .await
            .map_err(caught_nothing)?;
        let redirect_uri = interactive_redirect_uri(pinned, socket.port());
        let asking = InteractiveAuthorization {
            opener,
            socket: socket.as_ref(),
            cancel,
        };
        self.authorize(options, &redirect_uri, &asking, cancel).await
    }

    /// Runs the whole exchange, from the refusal to a credential.
    ///
    /// `redirect_uri` is where the grant comes back to, and `asking` is what
    /// carries the request there.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError`] when a document could not be read, when the
    /// server offers nothing this client can do, when the grant does not answer
    /// the request that was made, or when the caller gave up. An authorization
    /// server answering under a name nobody asked for is
    /// [`AuthorizationResult::IssuerMismatch`] rather than a failure, because
    /// both names are what a person needs in order to judge it.
    pub async fn authorize(
        &self,
        options: &AuthorizationOptions<'_>,
        redirect_uri: &str,
        asking: &dyn AuthorizationRequest,
        cancel: &CancelToken,
    ) -> Result<AuthorizationResult, AuthorizationError> {
        let wire = self.wire(cancel);
        let Discovered {
            endpoint,
            resource,
            prm,
            metadata,
        } = match discover(wire, options, cancel).await? {
            Discovery::Found(found) => *found,
            Discovery::IssuerMismatch(mismatch) => return Ok(AuthorizationResult::IssuerMismatch(mismatch)),
        };
        let authorization_endpoint = metadata
            .authorization_endpoint
            .as_deref()
            .ok_or(AuthorizationError::AuthorizationMetadataUnavailable)?;
        if !metadata.supports(Capability::S256) {
            return Err(AuthorizationError::PkceS256Unsupported);
        }

        let registration =
            resolve_client_registration(wire, &metadata, &resource, options.config, redirect_uri).await?;
        still_wanted(cancel)?;

        let scope = requested_scope(
            &options.config.scopes,
            options.challenge.scope.as_deref(),
            &prm.scopes_supported,
            options.previous_scope,
            metadata.scopes_supported.iter().any(|value| value == "offline_access"),
        )?;

        let mut verifier_entropy = [0_u8; 48];
        self.entropy.fill(&mut verifier_entropy);
        let pkce = generate_pkce(&verifier_entropy);
        let mut state_entropy = [0_u8; 32];
        self.entropy.fill(&mut state_entropy);
        let state = encode_url_safe_no_pad(&state_entropy);

        let authorization_url = build_authorization_url(&AuthorizationUrl {
            endpoint: authorization_endpoint,
            client_id: &registration.client_id,
            redirect_uri,
            resource: &resource,
            state: &state,
            code_challenge: &pkce.challenge,
            scope: scope.as_deref(),
        });
        still_wanted(cancel)?;
        let callback = asking.ask(authorization_url.expose_text(), redirect_uri).await?;
        still_wanted(cancel)?;
        if let Err(refusal) = validate_authorization_response(
            state.as_bytes(),
            &metadata.issuer,
            metadata.authorization_response_iss_parameter_supported,
            &callback,
        ) {
            let AuthorizationResponseError::IssuerMismatch = refusal else {
                return Err(refusal.into());
            };
            let returned = callback.issuer.as_deref().ok_or(AuthorizationError::InvalidCallback)?;
            return Ok(AuthorizationResult::IssuerMismatch(IssuerMismatch::new(
                IssuerMismatchSource::AuthorizationResponse,
                &metadata.issuer,
                returned,
            )));
        }

        let grant = exchange_authorization_code(
            wire,
            self.clock.as_ref(),
            &CodeExchange {
                metadata: &metadata,
                registration: &registration,
                code: &callback.code,
                verifier: &pkce.verifier,
                redirect_uri,
                resource: &resource,
                scope: scope.as_deref(),
            },
        )
        .await?;
        still_wanted(cancel)?;

        Ok(AuthorizationResult::Credentials(Box::new(
            grant.into_credentials(endpoint, resource, *metadata),
        )))
    }

    /// Trades a refresh token for a fresh credential.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError::RefreshTokenMissing`] for a credential that never
    /// carried one, [`AuthorizationError::RefreshRejected`] when the issuer
    /// declares the grant dead, [`AuthorizationError::RefreshUnavailable`] when
    /// it refuses for any other reason, and [`AuthorizationError::Cancelled`] or
    /// [`AuthorizationError::TimedOut`] when the caller's budget runs out.
    pub async fn refresh(
        &self,
        credentials: &Credentials,
        control: &RefreshControl<'_>,
    ) -> Result<Credentials, AuthorizationError> {
        within(
            self.timer.as_ref(),
            control.budget,
            control.cancel,
            self.refresh_core(credentials, control.cancel),
        )
        .await?
    }

    /// Tells the issuer this credential is finished with.
    ///
    /// Both tokens are offered, and the first refusal is what comes back, so a
    /// server that takes one and refuses the other still hears about both.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError::RevocationEndpointMissing`] for a credential that
    /// names nowhere to revoke it, and [`AuthorizationError::RevocationFailed`]
    /// when the issuer refuses.
    pub async fn revoke(&self, credentials: &Credentials, cancel: &CancelToken) -> Result<(), AuthorizationError> {
        let endpoint = credentials
            .revocation_endpoint
            .as_deref()
            .ok_or(AuthorizationError::RevocationEndpointMissing)?;
        let wire = self.wire(cancel);
        let mut refusal = None;
        if let Some(token) = credentials.refresh_token.as_ref()
            && let Err(error) = revoke_token(wire, credentials, endpoint, token, "refresh_token").await
        {
            refusal = Some(error);
        }
        let access = revoke_token(wire, credentials, endpoint, &credentials.access_token, "access_token").await;
        match (refusal, access) {
            (Some(error), _) | (None, Err(error)) => Err(error),
            (None, Ok(())) => Ok(()),
        }
    }

    async fn refresh_core(
        &self,
        credentials: &Credentials,
        cancel: &CancelToken,
    ) -> Result<Credentials, AuthorizationError> {
        let refresh_token = credentials
            .refresh_token
            .as_ref()
            .ok_or(AuthorizationError::RefreshTokenMissing)?;
        validate_contacted_url(&credentials.token_endpoint, &credentials.resource)?;
        let mut form = Form::new();
        form.append_text("grant_type", "refresh_token");
        form.append("refresh_token", refresh_token.expose().as_bytes());
        form.append_text("resource", &credentials.resource);
        let authorization = authenticate_client(
            &mut form,
            &credentials.token_endpoint_auth_method,
            credentials.client_id.as_deref(),
            credentials.client_secret.as_ref(),
        )?;

        let response = self
            .wire(cancel)
            .send(
                Method::Post,
                &credentials.token_endpoint,
                &Payload::Form {
                    body: form.body(),
                    authorization: authorization.as_ref(),
                },
                Redirects::Returned,
            )
            .await?;
        if response.rejects_grant() {
            return Err(AuthorizationError::RefreshRejected);
        }
        if !response.is_ok() || response.names_an_error() {
            return Err(AuthorizationError::RefreshUnavailable);
        }
        let object = response.json()?;
        let token_type = optional_text(&object, "token_type")?;
        if let Some(value) = token_type.as_deref()
            && !sendable_as_bearer(value)
        {
            return Err(AuthorizationError::InvalidTokenResponse);
        }

        let mut next = credentials.clone();
        next.access_token = access_token(&object)?;
        if let Some(replacement) = renewal_token(&object)? {
            next.refresh_token = Some(replacement);
        }
        if let Some(replacement) = optional_text(&object, "scope")? {
            next.scope = replacement;
        }
        if let Some(replacement) = token_type {
            next.token_type = replacement;
        }
        next.expires_at_ms = token_expires_at(&object, now_ms(self.clock.as_ref()))?;
        Ok(next)
    }

    fn wire<'run>(&'run self, cancel: &'run CancelToken) -> Wire<'run> {
        Wire {
            http: self.http.as_ref(),
            timer: self.timer.as_ref(),
            cancel,
        }
    }
}

/// Refuses to go on once the caller has stopped waiting for an answer.
fn still_wanted(cancel: &CancelToken) -> Result<(), AuthorizationError> {
    if cancel.is_cancelled() {
        return Err(AuthorizationError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
