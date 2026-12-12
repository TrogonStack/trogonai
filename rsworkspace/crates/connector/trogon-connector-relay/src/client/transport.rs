use std::future::Future;
use std::time::Duration;

use super::SignedRelayRequest;
use super::constants::MAX_RELAY_RESPONSE_BYTES;

/// The relay response. A relay-generated failure is still an HTTP response;
/// the caller inspects `status` and the `trogon-connection-response` header.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelayFetchResponse {
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
}

impl RelayFetchResponse {
    #[must_use]
    pub const fn new(status: u16, headers: Vec<(String, Vec<u8>)>, body: Vec<u8>) -> Self {
        Self { status, headers, body }
    }

    #[must_use]
    pub const fn status(&self) -> u16 {
        self.status
    }

    #[must_use]
    pub fn headers(&self) -> &[(String, Vec<u8>)] {
        &self.headers
    }

    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    #[must_use]
    pub fn into_body(self) -> Vec<u8> {
        self.body
    }
}

/// Sends one signed relay request.
pub trait RelayTransport: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn send(&self, request: SignedRelayRequest)
    -> impl Future<Output = Result<RelayFetchResponse, Self::Error>> + Send;
}

/// HTTPS transport for the relay origin. It never follows redirects and never
/// adds an unsigned header.
#[derive(Clone, Debug)]
pub struct HttpsRelayTransport {
    client: reqwest::Client,
}

impl HttpsRelayTransport {
    pub fn new(timeout: Duration) -> Result<Self, RelayTransportError> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .build()
            .map_err(|_| RelayTransportError::Client)?;
        Ok(Self { client })
    }
}

impl RelayTransport for HttpsRelayTransport {
    type Error = RelayTransportError;

    async fn send(&self, request: SignedRelayRequest) -> Result<RelayFetchResponse, Self::Error> {
        let method =
            reqwest::Method::from_bytes(request.method().as_bytes()).map_err(|_| RelayTransportError::Method)?;
        let mut builder = self.client.request(method, request.url());
        for (name, value) in request.headers() {
            let name =
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| RelayTransportError::Header)?;
            let value =
                reqwest::header::HeaderValue::from_bytes(value.as_bytes()).map_err(|_| RelayTransportError::Header)?;
            builder = builder.header(name, value);
        }
        if !request.body().is_empty() {
            builder = builder.body(request.body().to_vec());
        }
        let mut response = builder.send().await.map_err(RelayTransportError::Request)?;
        let status = response.status().as_u16();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RELAY_RESPONSE_BYTES as u64)
        {
            return Err(RelayTransportError::ResponseTooLarge);
        }
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
            .collect();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(RelayTransportError::Request)? {
            if body.len().saturating_add(chunk.len()) > MAX_RELAY_RESPONSE_BYTES {
                return Err(RelayTransportError::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(RelayFetchResponse::new(status, headers, body))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RelayTransportError {
    #[error("the relay HTTP client could not be built")]
    Client,
    #[error("the relay request method is invalid")]
    Method,
    #[error("the relay request header is invalid")]
    Header,
    #[error("the relay request failed")]
    Request(#[source] reqwest::Error),
    #[error("the relay response exceeded the finite profile bound")]
    ResponseTooLarge,
}

#[cfg(test)]
mod tests;
