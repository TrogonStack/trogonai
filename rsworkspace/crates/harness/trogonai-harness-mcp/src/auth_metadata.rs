//! Where an MCP server's OAuth metadata is published, and what it has to say
//! before a client will act on it.
//!
//! The URL builders return a list rather than one URL because the well-known
//! layout changed between specifications and a server may still only answer at
//! the older spelling. They are tried in order, most specific first.

use serde_json::{Map, Value};

use crate::auth::{self, IssuerMismatch, IssuerMismatchSource};
use crate::uri;

mod constants;
use constants::{MAX_SCOPE_TOKEN_BYTES, MAX_SCOPE_TOKENS};

/// Why a metadata document, or the name it was fetched under, cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum MetadataError {
    /// The text is not a URL this client will fetch metadata for.
    #[error("the resource is not a URL metadata can be discovered for")]
    InvalidEndpoint,
    /// The issuer is not a URL an authorization server may be published at.
    #[error("the issuer is not a URL an authorization server may live at")]
    InvalidIssuer,
    /// The document is not a JSON object.
    #[error("the metadata document is not a JSON object")]
    NotAnObject,
    /// A field the document has to carry is not there.
    #[error("the metadata document is missing a required field")]
    MissingField,
    /// A field is there but is not the shape it has to be.
    #[error("the metadata document carries a field of the wrong shape")]
    InvalidField,
    /// A field naming a URL does not name one a credential may be sent to.
    #[error("the metadata document names a URL a credential may not be sent to")]
    InvalidUrl,
    /// The resource the document claims is not the one being authenticated for.
    #[error("the metadata names a resource that does not cover this server")]
    ResourceMismatch,
}

/// Why a scope cannot be asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ScopeError {
    /// A token carried a byte a scope token may not carry, or was too long.
    #[error("a scope token is empty, over-long, or carries a character a scope may not")]
    InvalidToken,
    /// More scopes were asked for than one request may carry.
    #[error("more scopes were asked for than one authorization request may carry")]
    TooManyTokens,
}

/// What a resource server says about who authorizes access to it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResourceMetadata {
    /// The canonical name of the resource, as the resource itself spells it.
    pub resource: String,
    /// The authorization servers that speak for it, most preferred first.
    pub authorization_servers: Vec<String>,
    /// The scopes it understands, when it lists them.
    pub scopes_supported: Vec<String>,
}

/// What an authorization server says about how to authorize against it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AuthorizationMetadata {
    /// The issuer identity the server answers as.
    pub issuer: String,
    /// Where a person is sent to approve the request.
    pub authorization_endpoint: Option<String>,
    /// Where a code is exchanged and a token is renewed.
    pub token_endpoint: String,
    /// Where a client registers itself, when the server accepts registrations.
    pub registration_endpoint: Option<String>,
    /// Where a token is given back, when the server accepts one.
    pub revocation_endpoint: Option<String>,
    /// The scopes the server understands.
    pub scopes_supported: Vec<String>,
    /// The grant types it will honour.
    pub grant_types_supported: Vec<String>,
    /// How a client may authenticate at the token endpoint.
    pub token_endpoint_auth_methods_supported: Vec<String>,
    /// The PKCE challenge methods it accepts.
    pub code_challenge_methods_supported: Vec<String>,
    /// Whether a client may identify itself by a metadata document URL.
    pub client_id_metadata_document_supported: bool,
    /// Whether the server names itself on the authorization redirect.
    pub authorization_response_iss_parameter_supported: bool,
}

/// One thing a client needs to know whether an authorization server does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Capability {
    /// PKCE with a SHA-256 challenge.
    S256,
    /// Renewing a token without sending the person back to the browser.
    RefreshToken,
    /// Client authentication in the `Authorization` header.
    ClientSecretBasic,
    /// Client authentication in the request body.
    ClientSecretPost,
    /// No client authentication at all.
    NoClientAuthentication,
}

impl AuthorizationMetadata {
    /// Whether the server advertises `capability`.
    #[must_use]
    pub fn supports(&self, capability: Capability) -> bool {
        let (list, needle) = match capability {
            Capability::S256 => (&self.code_challenge_methods_supported, "S256"),
            Capability::RefreshToken => (&self.grant_types_supported, "refresh_token"),
            Capability::ClientSecretBasic => (&self.token_endpoint_auth_methods_supported, "client_secret_basic"),
            Capability::ClientSecretPost => (&self.token_endpoint_auth_methods_supported, "client_secret_post"),
            Capability::NoClientAuthentication => (&self.token_endpoint_auth_methods_supported, "none"),
        };
        list.iter().any(|value| value == needle)
    }
}

/// What reading an authorization server's metadata found.
///
/// An issuer that answers under a name nobody asked for is kept as its own
/// outcome rather than a failure, because both names are what a person needs to
/// see to judge it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AuthorizationMetadataOutcome {
    /// The server answered as the issuer it was asked for.
    Metadata(Box<AuthorizationMetadata>),
    /// The server answered as somebody else.
    IssuerMismatch(IssuerMismatch),
}

/// The URLs a resource server's protected-resource metadata may live at.
///
/// A server reached at a path publishes its metadata under that path first,
/// with the origin-wide document as the fallback for servers that predate the
/// path-scoped spelling.
///
/// # Errors
///
/// [`MetadataError::InvalidEndpoint`] when the resource is not a URL naming a
/// host, or when its path does not resolve to text.
pub fn protected_resource_metadata_urls(resource: &str) -> Result<Vec<String>, MetadataError> {
    let parsed = uri::parse(resource).map_err(|_| MetadataError::InvalidEndpoint)?;
    let origin = auth::origin(&parsed).map_err(|_| MetadataError::InvalidEndpoint)?;
    let path = auth::raw_path(&parsed).map_err(|_| MetadataError::InvalidEndpoint)?;

    let mut urls = Vec::new();
    if path != "/" {
        let suffix = if path.starts_with('/') {
            path.clone()
        } else {
            format!("/{path}")
        };
        urls.push(format!("{origin}/.well-known/oauth-protected-resource{suffix}"));
    }
    urls.push(format!("{origin}/.well-known/oauth-protected-resource"));
    Ok(urls)
}

/// The URLs an authorization server's metadata may live at.
///
/// An issuer with a path gets the two path-scoped spellings first and then the
/// one older OpenID deployments answer at, where the discovery suffix is
/// appended to the issuer rather than inserted into it.
///
/// # Errors
///
/// [`MetadataError::InvalidIssuer`] when the issuer is not a URL a credential
/// may be sent to, or carries a query or a fragment. An issuer is an identity
/// as much as an address, so anything that could make two spellings of one
/// issuer is refused rather than normalized away.
pub fn authorization_metadata_urls(issuer: &str) -> Result<Vec<String>, MetadataError> {
    let parsed = uri::parse(issuer).map_err(|_| MetadataError::InvalidIssuer)?;
    if !auth::is_secure_or_loopback(&parsed) || parsed.query.is_some() || parsed.fragment.is_some() {
        return Err(MetadataError::InvalidIssuer);
    }
    let origin = auth::origin(&parsed).map_err(|_| MetadataError::InvalidIssuer)?;
    let path = auth::raw_path(&parsed).map_err(|_| MetadataError::InvalidIssuer)?;
    let trimmed = path.trim_matches('/');

    if trimmed.is_empty() {
        return Ok(vec![
            format!("{origin}/.well-known/oauth-authorization-server"),
            format!("{origin}/.well-known/openid-configuration"),
        ]);
    }
    Ok(vec![
        format!("{origin}/.well-known/oauth-authorization-server/{trimmed}"),
        format!("{origin}/.well-known/openid-configuration/{trimmed}"),
        format!("{issuer}/.well-known/openid-configuration"),
    ])
}

/// Reads a resource server's protected-resource metadata.
///
/// The resource the document names is canonicalised and then checked to cover
/// `expected_resource`, so a server cannot publish metadata that hands
/// authority over somebody else's endpoint to its own issuer.
///
/// # Errors
///
/// [`MetadataError`] when the document is not an object, is missing the
/// resource or the authorization server list, lists no authorization servers,
/// or names a resource that does not cover the endpoint being authenticated.
pub fn parse_resource_metadata(bytes: &[u8], expected_resource: &str) -> Result<ResourceMetadata, MetadataError> {
    let object = object_of(bytes)?;
    let resource = required_string(&object, "resource")?;
    let canonical = auth::canonical_resource(resource).map_err(|_| MetadataError::InvalidUrl)?;
    if !resource_covers_endpoint(&canonical, expected_resource) {
        return Err(MetadataError::ResourceMismatch);
    }
    let authorization_servers = required_string_array(&object, "authorization_servers")?;
    if authorization_servers.is_empty() {
        return Err(MetadataError::InvalidField);
    }
    Ok(ResourceMetadata {
        resource: canonical,
        authorization_servers,
        scopes_supported: optional_string_array(&object, "scopes_supported")?,
    })
}

/// Reads an authorization server's metadata, insisting it is the right server.
///
/// # Errors
///
/// [`MetadataError`] when the document is not an object, is missing the issuer
/// or either endpoint, or names a URL a credential may not be sent to. An
/// issuer that does not match comes back as
/// [`AuthorizationMetadataOutcome::IssuerMismatch`] rather than as an error,
/// because it is a thing to show a person rather than a malformed document.
pub fn parse_authorization_metadata(
    bytes: &[u8],
    expected_issuer: &str,
) -> Result<AuthorizationMetadataOutcome, MetadataError> {
    let object = object_of(bytes)?;
    let issuer = required_string(&object, "issuer")?;
    if issuer != expected_issuer {
        return Ok(AuthorizationMetadataOutcome::IssuerMismatch(IssuerMismatch::new(
            IssuerMismatchSource::AuthorizationMetadata,
            expected_issuer,
            issuer,
        )));
    }
    Ok(AuthorizationMetadataOutcome::Metadata(Box::new(
        AuthorizationMetadata {
            issuer: String::from(issuer),
            authorization_endpoint: optional_url(&object, "authorization_endpoint")?,
            token_endpoint: required_url(&object, "token_endpoint")?,
            registration_endpoint: optional_url(&object, "registration_endpoint")?,
            revocation_endpoint: optional_url(&object, "revocation_endpoint")?,
            scopes_supported: optional_string_array(&object, "scopes_supported")?,
            grant_types_supported: optional_string_array(&object, "grant_types_supported")?,
            token_endpoint_auth_methods_supported: optional_string_array_or(
                &object,
                "token_endpoint_auth_methods_supported",
                "client_secret_basic",
            )?,
            code_challenge_methods_supported: optional_string_array(&object, "code_challenge_methods_supported")?,
            client_id_metadata_document_supported: optional_bool(&object, "client_id_metadata_document_supported"),
            authorization_response_iss_parameter_supported: optional_bool(
                &object,
                "authorization_response_iss_parameter_supported",
            ),
        },
    )))
}

/// The scope one authorization request should ask for.
///
/// What the server asked for in its refusal wins over what the person
/// configured, which wins over what the server merely advertises. Whatever the
/// last attempt was granted is always carried forward first, so re-authorizing
/// for one more scope does not silently drop the scopes already held.
///
/// # Errors
///
/// [`ScopeError`] when a token is over-long or carries a character a scope
/// token may not, or when more distinct tokens are asked for than one request
/// may carry.
pub fn requested_scope(
    configured: &[String],
    challenge_scope: Option<&str>,
    metadata_scopes: &[String],
    previous_scope: Option<&str>,
    request_offline_access: bool,
) -> Result<Option<String>, ScopeError> {
    let mut tokens: Vec<&str> = Vec::new();
    append_scope_tokens(&mut tokens, previous_scope)?;
    if let Some(scope) = challenge_scope {
        append_scope_tokens(&mut tokens, Some(scope))?;
    } else if configured.is_empty() {
        for scope in metadata_scopes {
            append_scope_tokens(&mut tokens, Some(scope))?;
        }
    } else {
        for scope in configured {
            append_scope_tokens(&mut tokens, Some(scope))?;
        }
    }
    if request_offline_access {
        append_unique(&mut tokens, "offline_access")?;
    }
    if tokens.is_empty() {
        return Ok(None);
    }
    Ok(Some(tokens.join(" ")))
}

fn append_scope_tokens<'scope>(tokens: &mut Vec<&'scope str>, scope: Option<&'scope str>) -> Result<(), ScopeError> {
    let Some(scope) = scope else {
        return Ok(());
    };
    for token in scope.split([' ', '\t', '\r', '\n']).filter(|t| !t.is_empty()) {
        append_unique(tokens, token)?;
    }
    Ok(())
}

fn append_unique<'scope>(tokens: &mut Vec<&'scope str>, value: &'scope str) -> Result<(), ScopeError> {
    if value.is_empty() {
        return Ok(());
    }
    if value.len() > MAX_SCOPE_TOKEN_BYTES {
        return Err(ScopeError::InvalidToken);
    }
    if !value.bytes().all(is_scope_byte) {
        return Err(ScopeError::InvalidToken);
    }
    if tokens.contains(&value) {
        return Ok(());
    }
    if tokens.len() >= MAX_SCOPE_TOKENS {
        return Err(ScopeError::TooManyTokens);
    }
    tokens.push(value);
    Ok(())
}

/// The printable ASCII a scope token may carry, which is everything except the
/// space, the double quote and the backslash.
const fn is_scope_byte(byte: u8) -> bool {
    matches!(byte, 0x21 | 0x23..=0x5b | 0x5d..=0x7e)
}

/// Whether a resource named in metadata covers the endpoint being reached.
///
/// A resource covers a longer endpoint only at a path boundary, so
/// `https://example.com/a` does not cover `https://example.com/ab`.
fn resource_covers_endpoint(resource: &str, endpoint: &str) -> bool {
    if resource == endpoint {
        return true;
    }
    let Some(rest) = endpoint.strip_prefix(resource) else {
        return false;
    };
    resource.ends_with('/') || resource.is_empty() || rest.starts_with('/')
}

fn object_of(bytes: &[u8]) -> Result<Map<String, Value>, MetadataError> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(object)) => Ok(object),
        _ => Err(MetadataError::NotAnObject),
    }
}

fn required_string<'object>(object: &'object Map<String, Value>, key: &str) -> Result<&'object str, MetadataError> {
    match object.get(key) {
        None => Err(MetadataError::MissingField),
        Some(Value::String(value)) if !value.is_empty() => Ok(value),
        Some(_) => Err(MetadataError::InvalidField),
    }
}

fn required_url(object: &Map<String, Value>, key: &str) -> Result<String, MetadataError> {
    let value = required_string(object, key)?;
    check_url(value)?;
    Ok(String::from(value))
}

fn optional_url(object: &Map<String, Value>, key: &str) -> Result<Option<String>, MetadataError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.is_empty() => {
            check_url(value)?;
            Ok(Some(value.clone()))
        }
        Some(_) => Err(MetadataError::InvalidUrl),
    }
}

fn check_url(value: &str) -> Result<(), MetadataError> {
    let parsed = uri::parse(value).map_err(|_| MetadataError::InvalidUrl)?;
    if !auth::is_secure_or_loopback(&parsed) || parsed.fragment.is_some() {
        return Err(MetadataError::InvalidUrl);
    }
    Ok(())
}

fn optional_bool(object: &Map<String, Value>, key: &str) -> bool {
    matches!(object.get(key), Some(Value::Bool(true)))
}

fn required_string_array(object: &Map<String, Value>, key: &str) -> Result<Vec<String>, MetadataError> {
    let value = object.get(key).ok_or(MetadataError::MissingField)?;
    string_array(value)
}

fn optional_string_array(object: &Map<String, Value>, key: &str) -> Result<Vec<String>, MetadataError> {
    match object.get(key) {
        None => Ok(Vec::new()),
        Some(value) => string_array(value),
    }
}

fn optional_string_array_or(
    object: &Map<String, Value>,
    key: &str,
    default_value: &str,
) -> Result<Vec<String>, MetadataError> {
    match object.get(key) {
        None => Ok(vec![String::from(default_value)]),
        Some(value) => string_array(value),
    }
}

fn string_array(value: &Value) -> Result<Vec<String>, MetadataError> {
    let Value::Array(items) = value else {
        return Err(MetadataError::InvalidField);
    };
    items
        .iter()
        .map(|item| match item {
            Value::String(text) if !text.is_empty() => Ok(text.clone()),
            _ => Err(MetadataError::InvalidField),
        })
        .collect()
}

#[cfg(test)]
mod tests;
