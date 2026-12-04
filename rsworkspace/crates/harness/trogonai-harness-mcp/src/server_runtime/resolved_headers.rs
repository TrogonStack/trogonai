//! The headers one remote server is reached with, worked out fresh.
//!
//! A remote server is sent three kinds of header: the ones written in its
//! configuration, the ones whose values are read from the environment when the
//! request goes out, and the one carrying credentials. The last is the reason
//! this is worked out again rather than kept: credentials are refreshed and
//! given up while the server stays configured, and a header set that outlived
//! the credentials in it would present a token that has been revoked.
//!
//! A server whose credentials are being given up right now resolves to nothing
//! at all. Half a logout is the one moment when what to present is genuinely
//! unknown, and presenting the old token then is what a logout is for
//! preventing.

use trogonai_harness_host::Environment;
use trogonai_harness_types::SecretBytes;

use crate::contract::{HttpHeader, McpTransport};
use crate::endpoint::{HeaderError, validate_header_value, validate_static_headers};
use crate::feature_cache::Digest;
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::server::McpServer;

/// The headers a request to one server carries, and the credential among them.
///
/// The authorization value is kept apart as well as in the list because it is
/// the one that has to be wiped when it is replaced, and because a caller
/// refreshing credentials wants to know whether there were any.
#[derive(Debug, Default)]
pub struct ResolvedHeaderSet {
    /// Everything the request is sent with, credentials included.
    pub headers: Vec<HttpHeader>,
    /// The `Authorization` value, when there is one.
    pub authorization: Option<SecretBytes>,
}

/// Why a server's headers could not be worked out.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HeaderResolutionError {
    /// Credentials are being given up, so what to present is not settled.
    #[error("the authenticated identity is being given up")]
    AuthorityChanged,
    /// A header names an environment variable that is not bound.
    #[error("the environment variable {0} a header reads from is not set")]
    HeaderEnvironmentMissing(
        /// The variable that is not bound.
        String,
    ),
    /// The bearer token names an environment variable that is not bound.
    #[error("the environment variable {0} the bearer token reads from is not set")]
    BearerEnvironmentMissing(
        /// The variable that is not bound.
        String,
    ),
    /// A header reads a value from an environment variable that runtime will not send.
    #[error("the environment variable {0} a header reads from holds a value that cannot be sent")]
    HeaderEnvironmentInvalid(
        /// The variable holding the value, never the value.
        String,
    ),
    /// The bearer token reads a value from an environment variable that runtime will not send.
    #[error("the environment variable {0} the bearer token reads from holds a value that cannot be sent")]
    BearerEnvironmentInvalid(
        /// The variable holding the value, never the value.
        String,
    ),
    /// The resulting set is not one the runtime will send.
    #[error("the resolved headers are not ones trogonai will send: {0}")]
    Invalid(#[source] HeaderError),
}

/// Works out the headers `server` is reached with right now.
///
/// # Errors
///
/// Returns [`HeaderResolutionError`] when credentials are being given up, when
/// a variable a header reads from is unset, or when what came out is not a
/// header set the runtime will send.
pub fn build_resolved_headers(
    server: &McpServer,
    environment: &dyn Environment,
) -> Result<ResolvedHeaderSet, HeaderResolutionError> {
    if server.auth_logout_in_progress {
        return Err(HeaderResolutionError::AuthorityChanged);
    }

    let mut headers = server.config.headers.clone();
    for reference in &server.config.header_env {
        let value = environment
            .var(&reference.env)
            .ok_or_else(|| HeaderResolutionError::HeaderEnvironmentMissing(reference.env.clone()))?;
        if validate_header_value(&value).is_err() {
            return Err(HeaderResolutionError::HeaderEnvironmentInvalid(reference.env.clone()));
        }
        headers.push(HttpHeader {
            name: reference.name.clone(),
            value,
        });
    }

    let authorization = bearer_header(server, environment)?;
    if let Some(value) = authorization.as_ref() {
        headers.push(HttpHeader {
            name: "Authorization".to_owned(),
            value: value.expose_text().to_owned(),
        });
    }
    validate_static_headers(&headers).map_err(HeaderResolutionError::Invalid)?;

    Ok(ResolvedHeaderSet { headers, authorization })
}

fn bearer_header(
    server: &McpServer,
    environment: &dyn Environment,
) -> Result<Option<SecretBytes>, HeaderResolutionError> {
    if let Some(credentials) = server.auth_credentials.as_ref() {
        return Ok(Some(SecretBytes::from_text(&credentials.bearer_header())));
    }
    let Some(variable) = server.config.bearer_token_env.as_ref() else {
        return Ok(None);
    };
    let token = environment
        .var(variable)
        .ok_or_else(|| HeaderResolutionError::BearerEnvironmentMissing(variable.clone()))?;
    if validate_header_value(&token).is_err() {
        return Err(HeaderResolutionError::BearerEnvironmentInvalid(variable.clone()));
    }
    Ok(Some(SecretBytes::from_text(&format!("Bearer {token}"))))
}

/// Works the headers out and puts them on the server, replacing what was there.
///
/// The old set is only let go once the new one exists, so a server whose
/// headers cannot be worked out keeps the ones it had rather than being left
/// with none.
///
/// # Errors
///
/// Returns whatever [`build_resolved_headers`] failed with, having changed
/// nothing.
pub fn refresh_resolved_headers(
    server: &mut McpServer,
    environment: &dyn Environment,
) -> Result<(), HeaderResolutionError> {
    let resolved = build_resolved_headers(server, environment)?;
    server.connection.resolved_headers = resolved.headers;
    server.connection.resolved_authorization = resolved.authorization;
    Ok(())
}

/// Which cached answers a request to `server` right now is entitled to.
///
/// A cached answer belongs to whoever asked for it, and who the runtime is to a remote
/// server is exactly what its headers say. So the identity is taken from the
/// headers as they resolve now, which is what makes a refreshed token, a
/// changed environment variable, or a logout land in a different partition
/// rather than being handed the previous identity's answers.
///
/// A server spoken to over a pipe has no headers and no ambient credential to
/// vary: every caller of a child process the runtime started is the same caller, so they
/// all share one identity.
///
/// # Errors
///
/// Returns whatever [`build_resolved_headers`] failed with.
pub fn current_auth_identity(
    server: &McpServer,
    environment: &dyn Environment,
) -> Result<Digest, HeaderResolutionError> {
    if matches!(server.config.transport, McpTransport::Stdio) {
        return Ok(auth_identity_for_headers(&[]));
    }
    let resolved = build_resolved_headers(server, environment)?;
    Ok(auth_identity_for_headers(&resolved.headers))
}

#[cfg(test)]
mod tests;
