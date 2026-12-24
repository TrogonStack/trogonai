//! Live OpenBao identity and capability probes used during binding validation.

use reqwest::{Request, StatusCode, Url, header};
use serde::de::DeserializeOwned;
use trogon_key_management::KeyOperationError;
use zeroize::Zeroizing;

use trogon_key_management_openbao::ExecuteHttp;

mod constants;

use constants::MAX_PROBE_RESPONSE_BYTES;

#[derive(Clone)]
pub(crate) struct NamespacedHttp<H> {
    inner: H,
    namespace: Option<header::HeaderValue>,
}

impl<H> NamespacedHttp<H> {
    pub(crate) fn new(inner: H, namespace: Option<header::HeaderValue>) -> Self {
        Self { inner, namespace }
    }
}

impl<H: ExecuteHttp + Sync> ExecuteHttp for NamespacedHttp<H> {
    type Error = H::Error;

    async fn execute(&self, mut request: Request) -> Result<reqwest::Response, Self::Error> {
        if let Some(namespace) = &self.namespace {
            request.headers_mut().insert("X-Vault-Namespace", namespace.clone());
        }
        self.inner.execute(request).await
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenBaoBackendIdentity {
    pub(crate) cluster_id: String,
    pub(crate) version: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenBaoKeyFacts {
    pub(crate) name: String,
    pub(crate) key_type: String,
    pub(crate) latest_version: u64,
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct HealthResponse {
    version: Option<String>,
    cluster_id: Option<String>,
    sealed: Option<bool>,
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct TransitKeyResponse {
    data: TransitKeyData,
}

#[derive(Debug, serde::Deserialize)]
struct TransitKeyData {
    name: String,
    #[serde(rename = "type")]
    key_type: String,
    #[serde(default)]
    supports_encryption: Option<bool>,
    #[serde(default)]
    supports_decryption: Option<bool>,
    #[serde(default)]
    derived: bool,
    #[serde(default)]
    latest_version: u64,
}

pub(crate) struct Probe<H> {
    http: H,
    token: Zeroizing<String>,
    timeout: std::time::Duration,
}

impl<H: ExecuteHttp> Probe<H> {
    pub(crate) fn new(http: H, token: Zeroizing<String>, timeout: std::time::Duration) -> Self {
        Self { http, token, timeout }
    }

    pub(crate) async fn get_json<T: DeserializeOwned>(&self, url: Url) -> Result<T, PreflightError<H::Error>> {
        match self.get_json_allow_status(url).await? {
            Ok(value) => Ok(value),
            Err(status) => Err(PreflightError::Provider(classify_status(status))),
        }
    }

    /// Returns the decoded body on success, or the provider status when the
    /// response is not successful. Callers that must distinguish denial from
    /// a missing key use the status instead of the coarse failure category.
    pub(crate) async fn get_json_allow_status<T: DeserializeOwned>(
        &self,
        url: Url,
    ) -> Result<Result<T, StatusCode>, PreflightError<H::Error>> {
        let mut request = Request::new(reqwest::Method::GET, url);
        let mut token = header::HeaderValue::from_str(self.token.as_str()).map_err(|_| PreflightError::InvalidToken)?;
        token.set_sensitive(true);
        request.headers_mut().insert("X-Vault-Token", token);
        request
            .headers_mut()
            .insert(header::ACCEPT, header::HeaderValue::from_static("application/json"));
        *request.timeout_mut() = Some(self.timeout);

        let mut response = self.http.execute(request).await.map_err(PreflightError::Transport)?;
        let status = response.status();
        if !status.is_success() {
            return Ok(Err(status));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(PreflightError::Body)? {
            if body.len() + chunk.len() > MAX_PROBE_RESPONSE_BYTES {
                return Err(PreflightError::InvalidResponse);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Ok(
            serde_json::from_slice(&body).map_err(|_| PreflightError::InvalidResponse)?
        ))
    }
}

pub(crate) fn backend_identity<E: std::error::Error + 'static>(
    health: HealthResponse,
) -> Result<OpenBaoBackendIdentity, PreflightError<E>> {
    if health.sealed != Some(false) {
        return Err(PreflightError::Provider(KeyOperationError::ProviderUnavailable));
    }
    let version = health
        .version
        .filter(|version| supported_version(version))
        .ok_or(PreflightError::UnsupportedVersion)?;
    let cluster_id = health
        .cluster_id
        .filter(|cluster_id| !cluster_id.is_empty())
        .ok_or(PreflightError::BackendIdentity)?;
    Ok(OpenBaoBackendIdentity { cluster_id, version })
}

pub(crate) fn key_facts<E: std::error::Error + 'static>(
    key: TransitKeyResponse,
    expected_name: &str,
) -> Result<OpenBaoKeyFacts, PreflightError<E>> {
    if key.data.name != expected_name {
        return Err(PreflightError::KeyPathMismatch);
    }
    if key.data.key_type != "aes256-gcm96"
        || key.data.derived
        || key.data.supports_encryption == Some(false)
        || key.data.supports_decryption == Some(false)
    {
        return Err(PreflightError::KeyCapability);
    }
    Ok(OpenBaoKeyFacts {
        name: key.data.name,
        key_type: key.data.key_type,
        latest_version: key.data.latest_version,
    })
}

fn supported_version(version: &str) -> bool {
    let version = version.strip_prefix('v').unwrap_or(version);
    let mut parts = version.split('.');
    let major = parts.next().and_then(|part| part.parse::<u64>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u64>().ok());
    matches!((major, minor), (Some(2), Some(6)))
}

pub(crate) fn classify_status(status: StatusCode) -> KeyOperationError {
    match status.as_u16() {
        403 | 404 => KeyOperationError::KeyUseDenied(trogon_key_management::KeyUseDenialReason::ProviderDenied),
        429 => KeyOperationError::ProviderThrottled,
        500..=599 => KeyOperationError::ProviderUnavailable,
        _ => KeyOperationError::InternalFailure,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PreflightError<E: std::error::Error + 'static> {
    #[error("invalid provider token header")]
    InvalidToken,
    #[error("provider transport failed: {0}")]
    Transport(#[source] E),
    #[error("provider response body failed: {0}")]
    Body(#[source] reqwest::Error),
    #[error("provider rejected the validation request: {0}")]
    Provider(KeyOperationError),
    #[error("provider returned an invalid response")]
    InvalidResponse,
    #[error("provider is not a supported OpenBao 2.6 deployment")]
    UnsupportedVersion,
    #[error("provider did not return a stable cluster identity")]
    BackendIdentity,
    #[error("provider key name does not match the exact native key path")]
    KeyPathMismatch,
    #[error("provider key does not support authenticated envelope wrapping")]
    KeyCapability,
}
