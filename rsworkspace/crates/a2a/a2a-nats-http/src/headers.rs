//! A2A spec request/response header negotiation.
//!
//! Implements the protocol-level header surface from
//! <https://a2a-protocol.org/latest/specification/>:
//! - `A2A-Version` (header or query parameter) negotiation on `Major.Minor` (§3.6).
//! - `A2A-Extensions` parsing, response echo of the activated subset, and the
//!   required-extension gate (§3.2.5, §3.3.2).
//! - `application/a2a+json` IANA media type emit on JSON responses.
//!
//! Failures answer `HTTP 400` with [`VERSION_NOT_SUPPORTED`] or
//! [`EXTENSION_SUPPORT_REQUIRED`], in the error shape of the binding the request
//! came in on: a JSON-RPC envelope on `POST /`, a `google.rpc.Status` elsewhere.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use a2a_nats::error::{EXTENSION_SUPPORT_REQUIRED, VERSION_NOT_SUPPORTED};
use axum::extract::{Query, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use jsonrpc_nats::ResponseId;

use crate::wire::{self, RestError};

pub use crate::constants::{A2A_EXTENSIONS_HEADER, A2A_MEDIA_TYPE, A2A_VERSION_HEADER, DEFAULT_A2A_VERSION};
use crate::constants::{AGENT_CARD_PATH, JSONRPC_PATH, UNVERSIONED_A2A_VERSION};

#[derive(Clone, Debug)]
pub struct SpecNegotiationConfig {
    /// Versions served, as `Major.Minor`.
    pub supported_versions: BTreeSet<String>,
    /// Extensions this agent activates when a client asks for them.
    pub supported_extensions: BTreeSet<String>,
    /// Extensions the agent card marks `required: true`; a request that does
    /// not ask for each of them is refused.
    pub required_extensions: BTreeSet<String>,
}

impl Default for SpecNegotiationConfig {
    fn default() -> Self {
        Self::new(DEFAULT_A2A_VERSION)
    }
}

impl SpecNegotiationConfig {
    pub fn new(version: impl AsRef<str>) -> Self {
        Self {
            supported_versions: BTreeSet::new(),
            supported_extensions: BTreeSet::new(),
            required_extensions: BTreeSet::new(),
        }
        .with_version(version)
    }

    /// Also serve `version`; a patch component is dropped (§3.6), and a
    /// value that is not `Major[.Minor]` is ignored since no request can match it.
    pub fn with_version(mut self, version: impl AsRef<str>) -> Self {
        self.supported_versions.extend(major_minor(version.as_ref()));
        self
    }

    pub fn with_extension(mut self, uri: impl Into<String>) -> Self {
        self.supported_extensions.insert(uri.into());
        self
    }

    /// Serve `uri` and refuse requests that do not activate it.
    pub fn with_required_extension(mut self, uri: impl Into<String>) -> Self {
        let uri = uri.into();
        self.supported_extensions.insert(uri.clone());
        self.required_extensions.insert(uri);
        self
    }
}

/// `Major.Minor` of a version string. A bare major reads as `.0` and anything
/// past the minor is ignored, since patch versions never affect compatibility.
fn major_minor(raw: &str) -> Option<String> {
    let mut parts = raw.trim().split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next().map_or(Some(0), |m| m.parse().ok())?;
    Some(format!("{major}.{minor}"))
}

/// The version a request asks for: the header, else the `A2A-Version` query
/// parameter (§3.6.1), else [`UNVERSIONED_A2A_VERSION`] (§3.6.2).
fn requested_version(request: &Request) -> String {
    let header = request.headers().get(&A2A_VERSION_HEADER).and_then(|v| v.to_str().ok());
    non_blank(header)
        .or_else(|| query_version(request.uri()))
        .unwrap_or_else(|| UNVERSIONED_A2A_VERSION.to_owned())
}

fn query_version(uri: &Uri) -> Option<String> {
    let Query(query) = Query::<HashMap<String, String>>::try_from_uri(uri).ok()?;
    let (_, value) = query
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(A2A_VERSION_HEADER.as_str()))?;
    non_blank(Some(value))
}

fn non_blank(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned)
}

/// Comma-separated extension URIs (§3.2.5), blanks dropped.
fn parse_extensions(raw: &str) -> BTreeSet<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|uri| !uri.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Result of header negotiation that downstream handlers can read off the request extensions.
#[derive(Clone, Debug, Default)]
pub struct NegotiatedSpec {
    pub version: String,
    pub activated_extensions: Vec<String>,
}

/// A negotiation failure in the error shape of the request's binding.
fn negotiation_error(request: &Request, code: i32, message: String) -> Response {
    let mut response = if request.method() == Method::POST && request.uri().path() == JSONRPC_PATH {
        (
            StatusCode::BAD_REQUEST,
            axum::Json(wire::error(&ResponseId::Null, code, message)),
        )
            .into_response()
    } else {
        RestError::new(code, message).into_response()
    };
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(A2A_MEDIA_TYPE));
    response
}

/// Agent card discovery comes before a client knows which versions an agent
/// speaks, so it is the one route that skips version negotiation.
fn is_discovery(request: &Request) -> bool {
    request.method() == Method::GET && request.uri().path() == AGENT_CARD_PATH
}

/// Axum middleware that negotiates A2A spec headers + media type on every request/response.
pub async fn negotiate(State(config): State<Arc<SpecNegotiationConfig>>, mut request: Request, next: Next) -> Response {
    let discovery = is_discovery(&request);
    let requested = requested_version(&request);
    let served_version = match major_minor(&requested) {
        Some(version) if config.supported_versions.contains(&version) => version,
        _ if discovery => DEFAULT_A2A_VERSION.to_owned(),
        _ => {
            return negotiation_error(
                &request,
                VERSION_NOT_SUPPORTED,
                format!("A2A protocol version `{requested}` is not supported by this agent"),
            );
        }
    };

    let requested_extensions = request
        .headers()
        .get(&A2A_EXTENSIONS_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(parse_extensions)
        .unwrap_or_default();

    if !discovery && let Some(missing) = config.required_extensions.difference(&requested_extensions).next() {
        return negotiation_error(
            &request,
            EXTENSION_SUPPORT_REQUIRED,
            format!("this agent requires the A2A extension `{missing}`"),
        );
    }

    let activated: Vec<String> = requested_extensions
        .intersection(&config.supported_extensions)
        .cloned()
        .collect();

    request.extensions_mut().insert(NegotiatedSpec {
        version: served_version.clone(),
        activated_extensions: activated.clone(),
    });

    let mut response = next.run(request).await;

    if let Ok(value) = HeaderValue::from_str(&served_version) {
        response.headers_mut().insert(&A2A_VERSION_HEADER, value);
    }
    if !activated.is_empty()
        && let Ok(value) = HeaderValue::from_str(&activated.join(","))
    {
        response.headers_mut().insert(&A2A_EXTENSIONS_HEADER, value);
    }

    let should_set_media_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.starts_with("application/json") || s.starts_with(A2A_MEDIA_TYPE))
        .unwrap_or(false);
    if should_set_media_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(A2A_MEDIA_TYPE));
    }

    response
}

/// Helper that returns a default-built shared config wrapped in an Arc.
pub fn default_config() -> Arc<SpecNegotiationConfig> {
    Arc::new(SpecNegotiationConfig::default())
}

#[cfg(test)]
mod tests;
