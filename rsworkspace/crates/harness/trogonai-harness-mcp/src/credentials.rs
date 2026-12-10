//! The OAuth credentials a server is reached with, and the redirect that
//! produced them.
//!
//! Everything secret here is a [`Credential`] or a [`SecretBytes`], both of
//! which overwrite themselves when they are dropped and refuse to print. The
//! reference passes the same values as plain slices and owes a `zeroAndFree` at
//! every exit; the obligation belongs to the type here instead.

use sha2::{Digest, Sha256};
use trogonai_harness_text::base64::encode_url_safe_no_pad;
use trogonai_harness_types::{Credential, SecretBytes};

mod constants;
pub use constants::{EXPIRY_SKEW_MS, MAX_DOCUMENT_BYTES, MAX_SCOPE_REAUTHORIZATIONS};

/// What the person configured for one server's OAuth client.
///
/// Every field is optional because every field has a discovered default: a
/// configuration that says nothing is a configuration that takes what the
/// authorization server advertises.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientConfig {
    /// The resource to ask for, overriding the endpoint's canonical form.
    pub resource: Option<String>,
    /// The issuer to trust, overriding the one discovery names.
    pub issuer: Option<String>,
    /// A client identifier already registered with the issuer.
    pub client_id: Option<String>,
    /// The secret that goes with `client_id`.
    pub client_secret: Option<Credential>,
    /// A URL the issuer can fetch this client's metadata from.
    pub client_metadata_url: Option<String>,
    /// The scopes to ask for, overriding the ones discovery advertises.
    pub scopes: Vec<String>,
    /// The loopback port an app registration pins its redirect to.
    pub callback_port: Option<u16>,
}

/// One server's OAuth credentials, with everything needed to judge and renew
/// them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credentials {
    /// The canonical spelling of the server these are for.
    pub endpoint: String,
    /// The resource the token was issued for.
    pub resource: String,
    /// The issuer that issued it.
    pub issuer: String,
    /// The client the token was issued to. None for a token traded for a
    /// workload authorization grant: the platform that signed the grant is
    /// trusted, and no client was registered.
    pub client_id: Option<String>,
    /// The secret that client authenticates with, when it has one.
    pub client_secret: Option<Credential>,
    /// The token itself.
    pub access_token: Credential,
    /// What a renewal is asked for with, when the issuer gave one.
    pub refresh_token: Option<Credential>,
    /// The scope the token was granted.
    pub scope: String,
    /// How the token is presented, normally `Bearer`.
    pub token_type: String,
    /// How the client authenticates at the token endpoint.
    pub token_endpoint_auth_method: String,
    /// When the token stops being accepted.
    pub expires_at_ms: i64,
    /// Where a fresh authorization starts, for an issuer that has one. A
    /// server that only takes machine grants (a workload authorization grant)
    /// publishes none.
    pub authorization_endpoint: Option<String>,
    /// Where a token is exchanged or renewed.
    pub token_endpoint: String,
    /// Where a token is given back, when the issuer accepts one.
    pub revocation_endpoint: Option<String>,
}

impl Credentials {
    /// Whether the token should be renewed before it is used again.
    ///
    /// True at the skew, not after it: a token whose remaining life is exactly
    /// the skew is one that could expire mid-request.
    #[must_use]
    pub fn needs_refresh(&self, now_ms: i64) -> bool {
        self.expires_at_ms.saturating_sub(EXPIRY_SKEW_MS) <= now_ms
    }

    /// The `Authorization` header value this token is sent as.
    #[must_use]
    pub fn bearer_header(&self) -> String {
        format!("Bearer {}", self.access_token.expose())
    }
}

/// The pair that ties an authorization request to the exchange that follows it.
///
/// The verifier is the secret and never leaves this machine until the code is
/// exchanged; the challenge is its digest and is what the browser carries. An
/// authorization server that only ever saw the challenge cannot forge the
/// exchange, which is the whole point of sending them at different times.
#[derive(Debug, PartialEq, Eq)]
pub struct Pkce {
    /// The secret proven at the token endpoint.
    pub verifier: SecretBytes,
    /// The digest sent to the authorization endpoint.
    pub challenge: String,
}

/// Derives a PKCE pair from 48 bytes of entropy.
///
/// The entropy is taken as an argument rather than drawn here, so the caller
/// names where its randomness comes from and a test can be given a fixed value.
#[must_use]
pub fn generate_pkce(entropy: &[u8; 48]) -> Pkce {
    let verifier = encode_url_safe_no_pad(entropy);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = encode_url_safe_no_pad(&digest);
    Pkce {
        verifier: SecretBytes::from_text(&verifier),
        challenge,
    }
}

/// How an attempt to authorize against one server ended.
///
/// The credentials are boxed because they are an order of magnitude larger than
/// the mismatch, and a caller that got the mismatch should not pay for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthorizationResult {
    /// The issuer authorized the client and handed back a token.
    Credentials(Box<Credentials>),
    /// The authorization server was not the one that was asked for.
    IssuerMismatch(crate::auth::IssuerMismatch),
}

/// What came back on the authorization redirect.
#[derive(Debug, PartialEq, Eq)]
pub struct AuthorizationResponse {
    /// The one-time code to exchange for a token.
    pub code: SecretBytes,
    /// The value that ties this redirect to the request that started it.
    pub state: SecretBytes,
    /// Which issuer says it answered, when the issuer sends one.
    pub issuer: Option<String>,
}

/// Why a redirect back from an authorization server cannot be acted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RedirectError {
    /// The location carried no query at all.
    #[error("the authorization redirect carries no query")]
    NotARedirect,
    /// The query did not carry the parameter the exchange needs.
    #[error("the authorization redirect is missing a required parameter")]
    MissingParameter,
    /// A percent escape in the query was not two hex digits.
    #[error("the authorization redirect contains a malformed percent escape")]
    MalformedEscape,
    /// A decoded parameter was not text.
    #[error("the authorization redirect contains a parameter that is not text")]
    NotText,
}

/// Why a redirect cannot be trusted even though it parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum AuthorizationResponseError {
    /// The redirect answers a request nobody here made.
    #[error("the authorization redirect carries a state nobody asked with")]
    StateMismatch,
    /// The issuer advertised that it names itself and then did not.
    #[error("the authorization redirect is missing the issuer it promised")]
    IssuerMissing,
    /// The redirect names an issuer other than the one asked for.
    #[error("the authorization redirect names a different issuer")]
    IssuerMismatch,
}

/// Whether a redirect that parsed is one this client may act on.
///
/// # Errors
///
/// [`AuthorizationResponseError`] when the redirect answers a different
/// request, or comes from an issuer other than the one asked for. A missing
/// issuer is a refusal only when the issuer's own metadata said it sends one:
/// an issuer that never promised it is not caught lying.
pub fn validate_authorization_response(
    expected_state: &[u8],
    expected_issuer: &str,
    issuer_parameter_required: bool,
    response: &AuthorizationResponse,
) -> Result<(), AuthorizationResponseError> {
    if expected_state != response.state.expose() {
        return Err(AuthorizationResponseError::StateMismatch);
    }
    match response.issuer.as_deref() {
        None if issuer_parameter_required => Err(AuthorizationResponseError::IssuerMissing),
        Some(issuer) if issuer != expected_issuer => Err(AuthorizationResponseError::IssuerMismatch),
        _ => Ok(()),
    }
}

/// Reads the code, state and issuer out of the URL the browser came back to.
///
/// Anything after a `#` is a fragment the browser never sends, so it is cut
/// before the query is read rather than parsed as one more parameter.
///
/// # Errors
///
/// [`RedirectError`] when the location has no query, when the code or the state
/// is not in it, or when a percent escape in the query is malformed.
pub fn parse_authorization_redirect(location: &str) -> Result<AuthorizationResponse, RedirectError> {
    let question = location.find('?').ok_or(RedirectError::NotARedirect)?;
    let rest = &location[question + 1..];
    let query = match rest.find('#') {
        Some(hash) => &rest[..hash],
        None => rest,
    };
    let code = query_value(query, "code")?.ok_or(RedirectError::MissingParameter)?;
    let state = query_value(query, "state")?.ok_or(RedirectError::MissingParameter)?;
    let issuer = match query_value(query, "iss")? {
        Some(bytes) => Some(String::from_utf8(bytes.expose().to_vec()).map_err(|_| RedirectError::NotText)?),
        None => None,
    };
    Ok(AuthorizationResponse { code, state, issuer })
}

fn query_value(query: &str, key: &str) -> Result<Option<SecretBytes>, RedirectError> {
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if name != key {
            continue;
        }
        return percent_decode(value).map(Some);
    }
    Ok(None)
}

fn percent_decode(value: &str) -> Result<SecretBytes, RedirectError> {
    let bytes = value.as_bytes();
    let mut out = SecretBytes::empty();
    out.reserve(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = bytes
                .get(index + 1)
                .and_then(|byte| hex_digit(*byte))
                .ok_or(RedirectError::MalformedEscape)?;
            let low = bytes
                .get(index + 2)
                .and_then(|byte| hex_digit(*byte))
                .ok_or(RedirectError::MalformedEscape)?;
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(if bytes[index] == b'+' { b' ' } else { bytes[index] });
            index += 1;
        }
    }
    Ok(out)
}

const fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
