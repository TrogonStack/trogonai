#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod auth;
mod constants;
mod http;
mod locator;
mod signing;
mod transport;

pub use auth::{
    ClientIdentitySource, JwtAssertionSource, OpenBaoLoginClient, OpenBaoLoginError, OpenBaoLoginToken,
    StaticClientIdentity, StaticJwtAssertion,
};
use base64::{Engine, engine::general_purpose::STANDARD};
pub use http::{ExecuteHttp, no_redirect_client};
use locator::Locator;
pub use locator::LocatorError;
use reqwest::{Request, StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};
pub use transport::{
    ClientIdentity, DeclaredEgress, DnsResolver, EgressDenialError, EgressPolicy, OpenBaoDestination, OpenBaoEndpoint,
    OpenBaoHttpClient, OpenBaoTransportError, PublicEgress, SystemDnsResolver, TrustRoots,
};
use trogon_key_management::{
    AuthenticatedBinding, Dek, KeyOperationError, KeyRef, KeyUsage, KeyUseDenialReason, MaterialSuite, UnwrapDek,
    WrapDek, WrappedDek, authorize_key_use,
};
use zeroize::Zeroizing;

use self::constants::{MAX_MOUNT_CONFIG_BYTES, MAX_RESPONSE_BYTES};

/// Builds a versioned API URL under a registration's configured base path.
pub fn transit_api_url(base: &Url, resource: &[&str]) -> Result<Url, KeyOperationError> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|()| KeyOperationError::InternalFailure)?
        .pop_if_empty()
        .push("v1")
        .extend(resource);
    Ok(url)
}

pub struct OpenBaoTransit<H, V> {
    http: H,
    address: Url,
    token: Zeroizing<String>,
    timeout: Duration,
    keys: BTreeMap<KeyRef, Locator>,
    admission: V,
}

impl<H, V> std::fmt::Debug for OpenBaoTransit<H, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenBaoTransit")
            .field("address", &self.address)
            .field("token", &"[REDACTED]")
            .field("timeout", &self.timeout)
            .field("bound_keys", &self.keys.len())
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid endpoint or timeout")]
    InvalidEndpoint,
    #[error("invalid transit locator")]
    Locator(#[from] LocatorError),
    #[error("key reference already bound")]
    AlreadyBound,
    #[error("invalid token header")]
    InvalidToken(#[source] reqwest::header::InvalidHeaderValue),
    #[error("http client construction failed")]
    HttpClient(#[source] reqwest::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum AdapterError<E: std::error::Error + 'static> {
    #[error("{0}")]
    Failure(#[from] KeyOperationError),
    #[error("provider transport unavailable")]
    Transport(#[source] E),
    #[error("provider response unavailable")]
    Body(#[source] reqwest::Error),
    #[error("invalid provider JSON")]
    Decode,
    #[error("invalid provider base64")]
    Base64,
}

impl<E: std::error::Error + 'static> AdapterError<E> {
    pub fn category(&self) -> KeyOperationError {
        match self {
            Self::Failure(failure) => *failure,
            Self::Transport(_) | Self::Body(_) => KeyOperationError::ProviderUnavailable,
            Self::Decode | Self::Base64 => KeyOperationError::InternalFailure,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MountError<E: std::error::Error + 'static> {
    #[error("invalid transit mount")]
    Locator(#[from] LocatorError),
    #[error("provider transport unavailable")]
    Transport(#[source] E),
    #[error("provider response unavailable")]
    Body(#[source] reqwest::Error),
    #[error("invalid provider JSON")]
    Decode,
    #[error("provider response too large")]
    ResponseTooLarge,
    #[error("provider rejected mount validation")]
    Provider(KeyOperationError),
    #[error("transit mount permits key upsert")]
    UpsertNotDisabled,
}

impl<V: trogon_key_management::KeyAdmissionView> OpenBaoTransit<reqwest::Client, V> {
    /// Builds the adapter with a transport that refuses redirects, so the
    /// provider token can never be forwarded to another origin.
    pub fn new(address: Url, token: Zeroizing<String>, timeout: Duration, admission: V) -> Result<Self, ConfigError> {
        let http = no_redirect_client().map_err(ConfigError::HttpClient)?;
        Self::with_http(http, address, token, timeout, admission)
    }
}

impl<H: ExecuteHttp, V: trogon_key_management::KeyAdmissionView> OpenBaoTransit<H, V> {
    /// Injects a transport. The caller must ensure it does not follow
    /// redirects, because every request carries the provider token.
    pub fn with_http(
        http: H,
        address: Url,
        token: Zeroizing<String>,
        timeout: Duration,
        admission: V,
    ) -> Result<Self, ConfigError> {
        if !matches!(address.scheme(), "http" | "https")
            || address.host_str().is_none()
            || !address.username().is_empty()
            || address.password().is_some()
            || address.query().is_some()
            || address.fragment().is_some()
            || timeout.is_zero()
        {
            return Err(ConfigError::InvalidEndpoint);
        }
        reqwest::header::HeaderValue::from_str(&token).map_err(ConfigError::InvalidToken)?;
        Ok(Self {
            http,
            address,
            token,
            timeout,
            keys: BTreeMap::new(),
            admission,
        })
    }

    pub fn bind_key(&mut self, key: KeyRef, mount: String, name: String) -> Result<(), ConfigError> {
        if self.keys.contains_key(&key) {
            return Err(ConfigError::AlreadyBound);
        }
        self.keys.insert(key, Locator::new(mount, name)?);
        Ok(())
    }

    /// Builds a versioned API URL under the registration's configured base path.
    pub fn api_url(&self, resource: &[&str]) -> Result<Url, KeyOperationError> {
        transit_api_url(&self.address, resource)
    }

    /// Registration validation: the mount must disable upsert so a deleted
    /// key cannot be recreated through an encrypt call.
    ///
    /// This performs provider I/O. The caller must first enforce the
    /// registration's lifecycle and admission; a paused registration must
    /// not be probed (ADR 0030 Decision 6).
    pub async fn validate_mount(&self, mount: &str) -> Result<(), MountError<H::Error>> {
        Locator::new(mount.to_owned(), "key".to_owned())?;
        let url = self.api_url(&[mount, "config", "keys"]).map_err(MountError::Provider)?;
        let mut request = Request::new(reqwest::Method::GET, url);
        self.apply_headers(&mut request).map_err(MountError::Provider)?;
        let mut response = self.http.execute(request).await.map_err(MountError::Transport)?;
        let status = response.status();
        if !status.is_success() {
            return Err(MountError::Provider(
                classify_status(status).unwrap_or(KeyOperationError::InternalFailure),
            ));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(MountError::Body)? {
            if body.len() + chunk.len() > MAX_MOUNT_CONFIG_BYTES {
                return Err(MountError::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        let config: MountConfig = serde_json::from_slice(&body).map_err(|_| MountError::Decode)?;
        if config.data.disable_upsert == Some(true) {
            Ok(())
        } else {
            Err(MountError::UpsertNotDisabled)
        }
    }

    fn apply_headers(&self, request: &mut Request) -> Result<(), KeyOperationError> {
        let mut token = reqwest::header::HeaderValue::from_str(self.token.as_str())
            .map_err(|_| KeyOperationError::InternalFailure)?;
        token.set_sensitive(true);
        request.headers_mut().insert("X-Vault-Token", token);
        request.headers_mut().insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        *request.timeout_mut() = Some(self.timeout);
        Ok(())
    }

    async fn call(
        &self,
        key: &KeyRef,
        binding: &AuthenticatedBinding,
        usage: KeyUsage,
        input: CallInput<'_>,
    ) -> Result<Zeroizing<Vec<u8>>, AdapterError<H::Error>> {
        let aad = STANDARD.encode(binding.canonical_bytes());
        let body = Zeroizing::new(
            serde_json::to_vec(&WireRequest {
                associated_data: &aad,
                plaintext: input.plaintext,
                ciphertext: input.ciphertext,
            })
            .map_err(|_| AdapterError::Decode)?,
        );
        self.post(key, binding, usage, body)
            .await?
            .map_err(|status| AdapterError::Failure(classify(status, usage)))
    }

    /// Authorizes `usage`, posts `body` to the key's operation path, and
    /// authorizes again before the reply is used: the provider is
    /// authoritative, but a pause observed while the request was in flight
    /// must still stop the result. A refusal comes back as its status, for
    /// the operation to classify.
    async fn post(
        &self,
        key: &KeyRef,
        binding: &AuthenticatedBinding,
        usage: KeyUsage,
        body: Zeroizing<Vec<u8>>,
    ) -> Result<Result<Zeroizing<Vec<u8>>, StatusCode>, AdapterError<H::Error>> {
        authorize_key_use(&self.admission, key, binding, usage).await?;
        let locator = self.locator(key)?;
        let url = self.api_url(&[&locator.mount, operation_path(usage), &locator.name])?;
        let mut request = Request::new(reqwest::Method::POST, url);
        self.apply_headers(&mut request)?;
        request.headers_mut().insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        *request.body_mut() = Some(bytes::Bytes::from_owner(body).into());
        let reply = self.send(request).await?;
        if reply.is_ok() {
            authorize_key_use(&self.admission, key, binding, usage).await?;
        }
        Ok(reply)
    }

    /// Sends an already-authorized request and reads its bounded body, or
    /// returns the status of a refusal.
    async fn send(&self, request: Request) -> Result<Result<Zeroizing<Vec<u8>>, StatusCode>, AdapterError<H::Error>> {
        let mut response = self.http.execute(request).await.map_err(AdapterError::Transport)?;
        let status = response.status();
        if !status.is_success() {
            return Ok(Err(status));
        }
        let mut body = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await.map_err(AdapterError::Body)? {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(AdapterError::Failure(KeyOperationError::InternalFailure));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Ok(body))
    }

    fn locator(&self, key: &KeyRef) -> Result<&Locator, AdapterError<H::Error>> {
        self.keys
            .get(key)
            .ok_or(AdapterError::Failure(KeyOperationError::KeyUseDenied(
                KeyUseDenialReason::ProviderDenied,
            )))
    }
}

fn operation_path(usage: KeyUsage) -> &'static str {
    match usage {
        KeyUsage::Wrap => "encrypt",
        KeyUsage::Unwrap => "decrypt",
        KeyUsage::Sign => "sign",
        KeyUsage::PublishVerificationKeys => "keys",
    }
}

fn classify_status(status: StatusCode) -> Option<KeyOperationError> {
    match status.as_u16() {
        403 | 404 => Some(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)),
        429 => Some(KeyOperationError::ProviderThrottled),
        500..=599 => Some(KeyOperationError::ProviderUnavailable),
        _ => None,
    }
}

fn classify(status: StatusCode, usage: KeyUsage) -> KeyOperationError {
    if let Some(failure) = classify_status(status) {
        return failure;
    }
    if status == StatusCode::BAD_REQUEST && usage == KeyUsage::Unwrap {
        return KeyOperationError::IntegrityFailure;
    }
    KeyOperationError::InternalFailure
}

#[derive(Default)]
struct CallInput<'a> {
    plaintext: Option<&'a str>,
    ciphertext: Option<&'a str>,
}

#[derive(Serialize)]
struct WireRequest<'a> {
    associated_data: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    plaintext: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ciphertext: Option<&'a str>,
}

#[derive(Deserialize)]
struct WireResponse<'a> {
    #[serde(borrow)]
    data: WireData<'a>,
}

#[derive(Deserialize)]
struct WireData<'a> {
    #[serde(borrow)]
    plaintext: Option<&'a str>,
    #[serde(borrow)]
    ciphertext: Option<&'a str>,
}

#[derive(Deserialize)]
struct MountConfig {
    data: MountConfigData,
}

#[derive(Deserialize)]
struct MountConfigData {
    disable_upsert: Option<bool>,
}

fn decode<E: std::error::Error + 'static>(body: &[u8]) -> Result<WireData<'_>, AdapterError<E>> {
    // Serde can include an unexpected response value in an error it returns.
    let response: WireResponse<'_> = serde_json::from_slice(body).map_err(|_| AdapterError::Decode)?;
    Ok(response.data)
}

fn plaintext<E: std::error::Error + 'static>(data: &WireData<'_>) -> Result<Dek, AdapterError<E>> {
    let text = data
        .plaintext
        .ok_or(AdapterError::Failure(KeyOperationError::InternalFailure))?;
    let mut bytes = Zeroizing::new(Vec::new());
    STANDARD
        .decode_vec(text, &mut bytes)
        .map_err(|_| AdapterError::Base64)?;
    Dek::new(bytes).map_err(|_| AdapterError::Failure(KeyOperationError::InternalFailure))
}

fn ciphertext<E: std::error::Error + 'static>(data: &WireData<'_>) -> Result<WrappedDek, AdapterError<E>> {
    let text = data
        .ciphertext
        .ok_or(AdapterError::Failure(KeyOperationError::InternalFailure))?;
    WrappedDek::new(MaterialSuite::Dek32V1, 1, text.as_bytes().to_vec())
        .map_err(|_| AdapterError::Failure(KeyOperationError::InternalFailure))
}

impl<H: ExecuteHttp + Sync, V: trogon_key_management::KeyAdmissionView> WrapDek for OpenBaoTransit<H, V> {
    type Error = AdapterError<H::Error>;

    async fn wrap_dek(
        &self,
        key: &KeyRef,
        dek: Dek,
        binding: &AuthenticatedBinding,
    ) -> Result<WrappedDek, Self::Error> {
        let encoded = Zeroizing::new(STANDARD.encode(dek.expose()));
        let body = self
            .call(
                key,
                binding,
                KeyUsage::Wrap,
                CallInput {
                    plaintext: Some(&encoded),
                    ciphertext: None,
                },
            )
            .await?;
        ciphertext(&decode(&body)?)
    }
}

impl<H: ExecuteHttp + Sync, V: trogon_key_management::KeyAdmissionView> UnwrapDek for OpenBaoTransit<H, V> {
    type Error = AdapterError<H::Error>;

    async fn unwrap_dek(
        &self,
        key: &KeyRef,
        wrapped: &WrappedDek,
        binding: &AuthenticatedBinding,
    ) -> Result<Dek, Self::Error> {
        if wrapped.suite() != MaterialSuite::Dek32V1 || wrapped.format_version() != 1 {
            return Err(AdapterError::Failure(KeyOperationError::IntegrityFailure));
        }
        let text = std::str::from_utf8(wrapped.adapter_payload())
            .map_err(|_| AdapterError::Failure(KeyOperationError::IntegrityFailure))?;
        let body = self
            .call(
                key,
                binding,
                KeyUsage::Unwrap,
                CallInput {
                    plaintext: None,
                    ciphertext: Some(text),
                },
            )
            .await?;
        plaintext(&decode(&body)?)
    }
}

#[cfg(test)]
mod tests;
