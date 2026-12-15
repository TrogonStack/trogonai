use trogon_connector_relay::{RelayFetchResponse, RelayTransport, SignedRelayRequest};

use super::RelayError;
use super::constants::MAX_RESPONSE_BYTES;

pub(super) struct OneShotHttps(reqwest::Client);

impl OneShotHttps {
    pub(super) fn new() -> Result<Self, RelayError> {
        trogon_std::tls::install_default_crypto_provider();
        let client = reqwest::Client::builder()
            .https_only(true)
            .http1_only()
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| RelayError::Configuration)?;
        Ok(Self(client))
    }
}

impl RelayTransport for OneShotHttps {
    type Error = RelayError;

    async fn send(&self, request: SignedRelayRequest) -> Result<RelayFetchResponse, Self::Error> {
        let mut builder = self.0.post(request.url());
        for (name, value) in request.headers() {
            builder = builder.header(name, value);
        }
        let mut reply = builder
            .body(request.body().to_vec())
            .send()
            .await
            .map_err(|_| RelayError::OutcomeUnknown)?;
        if !reply.status().is_success() || reply.content_length().is_some_and(|n| n > MAX_RESPONSE_BYTES as u64) {
            return Err(RelayError::Response);
        }
        let headers = reply
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
            .collect();
        let mut body = Vec::new();
        while let Some(chunk) = reply.chunk().await.map_err(|_| RelayError::OutcomeUnknown)? {
            if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
                return Err(RelayError::Response);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(RelayFetchResponse::new(reply.status().as_u16(), headers, body))
    }
}
