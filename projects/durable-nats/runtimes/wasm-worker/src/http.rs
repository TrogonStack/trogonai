use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::redirect;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::policy::{is_public, AddressScope, HttpDenial, HttpPolicy};

pub const HTTP_FUNCTION: &str = "wasm-worker:http";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Body(Vec<u8>);

impl Body {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

impl Serialize for Body {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Body {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD
            .decode(text)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HttpMethod(String);

impl HttpMethod {
    pub fn new(method: impl Into<String>) -> Self {
        Self(method.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HttpUrl(String);

impl HttpUrl {
    pub fn new(url: impl Into<String>) -> Self {
        Self(url.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HttpStatus(u16);

impl HttpStatus {
    pub fn new(status: u16) -> Self {
        Self(status)
    }

    pub fn get(self) -> u16 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: HttpUrl,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpResponse {
    pub status: HttpStatus,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HttpFailure(String);

impl HttpFailure {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "lowercase")]
pub enum HttpOutcome {
    Response(HttpResponse),
    Failure { message: HttpFailure },
    Denied { reason: HttpDenial },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    Failed(HttpFailure),
    Denied(HttpDenial),
}

impl From<HttpFailure> for HttpError {
    fn from(failure: HttpFailure) -> Self {
        Self::Failed(failure)
    }
}

impl From<HttpDenial> for HttpError {
    fn from(denial: HttpDenial) -> Self {
        Self::Denied(denial)
    }
}

#[async_trait]
pub trait HttpClient: Send + Sync {
    async fn send(&self, request: &HttpRequest) -> Result<HttpResponse, HttpError>;
}

pub struct ReqwestClient {
    timeout: Duration,
    policy: HttpPolicy,
}

impl ReqwestClient {
    pub fn new(timeout: Duration, policy: HttpPolicy) -> Self {
        Self { timeout, policy }
    }

    async fn validated_addresses(
        &self,
        host: &str,
        port: u16,
        scope: AddressScope,
    ) -> Result<(Vec<SocketAddr>, bool), HttpError> {
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
            return if scope == AddressScope::IncludingPrivate || is_public(ip) {
                Ok((vec![SocketAddr::new(ip, port)], false))
            } else {
                Err(HttpDenial::AddressNotAllowed.into())
            };
        }
        let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| HttpFailure::new(format!("dns lookup failed: {e}")))?
            .collect();
        if resolved.is_empty() {
            return Err(HttpFailure::new("dns lookup returned no addresses").into());
        }
        let permitted: Vec<SocketAddr> = resolved
            .into_iter()
            .filter(|addr| scope == AddressScope::IncludingPrivate || is_public(addr.ip()))
            .collect();
        if permitted.is_empty() {
            return Err(HttpDenial::AddressNotAllowed.into());
        }
        Ok((permitted, true))
    }
}

#[async_trait]
impl HttpClient for ReqwestClient {
    async fn send(&self, request: &HttpRequest) -> Result<HttpResponse, HttpError> {
        let method = reqwest::Method::from_bytes(request.method.as_str().as_bytes())
            .map_err(|e| HttpFailure::new(format!("invalid method: {e}")))?;
        let url = reqwest::Url::parse(request.url.as_str())
            .map_err(|e| HttpFailure::new(format!("invalid url: {e}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(HttpDenial::UnsupportedScheme.into());
        }
        let host = url
            .host_str()
            .ok_or_else(|| HttpFailure::new("invalid url: no host"))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| HttpFailure::new("invalid url: no port"))?;
        let scope = self
            .policy
            .scope_for(host, port)
            .ok_or(HttpDenial::HostNotAllowed)?;
        let (addrs, pin) = self.validated_addresses(host, port, scope).await?;

        let mut builder = reqwest::Client::builder()
            .timeout(self.timeout)
            .no_proxy()
            .redirect(redirect::Policy::none());
        if pin {
            builder = builder.resolve_to_addrs(host, &addrs);
        }
        let client = builder
            .build()
            .map_err(|e| HttpFailure::new(e.to_string()))?;

        let cap = self.policy.response_limit().get();
        let mut response = client
            .request(method, url)
            .body(request.body.as_bytes().to_vec())
            .send()
            .await
            .map_err(|e| HttpFailure::new(e.to_string()))?;
        let status = HttpStatus::new(response.status().as_u16());
        if response
            .content_length()
            .is_some_and(|len| len > cap as u64)
        {
            return Err(HttpDenial::ResponseTooLarge.into());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| HttpFailure::new(e.to_string()))?
        {
            if body.len() + chunk.len() > cap {
                return Err(HttpDenial::ResponseTooLarge.into());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpResponse {
            status,
            body: Body::new(body),
        })
    }
}
