//! The single bounded HTTPS transport for the reviewed provider identity query.

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HeaderValue};
use serde::Serialize;

use super::ports::{IdentityProviderTransport, ProviderIdentityResponse};
use super::profile::{self, IdentityGet, IdentityQuery, ReviewedRequest};
use super::response::MAX_IDENTITY_PROVIDER_RESPONSE_BYTES;
use trogon_connector_control::authorization_attempts::IdentityError;

mod constants;

pub use constants::{IDENTITY_CONNECT_TIMEOUT, IDENTITY_TOTAL_TIMEOUT};

#[derive(Serialize)]
struct GraphqlRequest {
    query: &'static str,
}

#[derive(Clone)]
pub struct ReqwestIdentityTransport {
    client: reqwest::Client,
}

impl ReqwestIdentityTransport {
    pub fn new() -> Result<Self, IdentityError> {
        trogon_std::install_default_crypto_provider();
        let client = reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(0)
            .connect_timeout(IDENTITY_CONNECT_TIMEOUT)
            .timeout(IDENTITY_TOTAL_TIMEOUT)
            .build()
            .map_err(|_| probe_failed("could not build the provider identity transport"))?;
        Ok(Self { client })
    }
}

impl IdentityProviderTransport for ReqwestIdentityTransport {
    async fn post_graphql(
        &self,
        query: &'static IdentityQuery,
        bearer: &[u8],
    ) -> Result<ProviderIdentityResponse, IdentityError> {
        self.send_reviewed(ReviewedRequest::Graphql(*query), bearer).await
    }

    async fn get_identity(
        &self,
        destination: &'static IdentityGet,
        bearer: &[u8],
    ) -> Result<ProviderIdentityResponse, IdentityError> {
        self.send_reviewed(ReviewedRequest::HttpGet(*destination), bearer).await
    }
}

impl ReqwestIdentityTransport {
    pub(super) fn build_request(&self, request: ReviewedRequest) -> Result<reqwest::RequestBuilder, IdentityError> {
        let url = request.url()?;
        match request {
            ReviewedRequest::Graphql(query) => {
                let body = serde_json::to_vec(&GraphqlRequest { query: query.document })
                    .map_err(|_| probe_failed("identity query could not be encoded"))?;
                Ok(self
                    .client
                    .post(url)
                    .header(CONTENT_TYPE, "application/json")
                    .body(body))
            }
            ReviewedRequest::HttpGet(_) => Ok(self.client.get(url)),
        }
    }

    async fn send_reviewed(
        &self,
        request: ReviewedRequest,
        bearer: &[u8],
    ) -> Result<ProviderIdentityResponse, IdentityError> {
        if !profile::profiles()?.iter().any(|profile| profile.request == request) {
            return Err(probe_failed("refused an unreviewed identity request"));
        }
        let builder = self.build_request(request)?;
        let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(bearer.len().saturating_add(7)));
        bytes.extend_from_slice(b"Bearer ");
        bytes.extend_from_slice(bearer);
        let mut authorization = HeaderValue::from_bytes(&bytes)
            .map_err(|_| probe_failed("staged access could not form an Authorization header"))?;
        authorization.set_sensitive(true);
        let response = builder
            .header(AUTHORIZATION, authorization)
            .header(ACCEPT, "application/json")
            .send()
            .await
            .map_err(|_| probe_failed("provider identity transport failed before a response"))?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let content_encoding = response
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if response
            .content_length()
            .is_some_and(|length| length > MAX_IDENTITY_PROVIDER_RESPONSE_BYTES as u64)
        {
            return Err(probe_failed("provider identity response exceeded its bound"));
        }
        let mut body = Vec::new();
        let mut response = response;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| probe_failed("provider identity response was incomplete"))?
        {
            if body.len().saturating_add(chunk.len()) > MAX_IDENTITY_PROVIDER_RESPONSE_BYTES {
                return Err(probe_failed("provider identity response exceeded its bound"));
            }
            body.extend_from_slice(&chunk);
        }
        if body.is_empty() && status == 200 {
            return Err(probe_failed("provider identity response had no body"));
        }
        Ok(ProviderIdentityResponse {
            status,
            content_type,
            content_encoding,
            body,
        })
    }
}

fn probe_failed(message: &'static str) -> IdentityError {
    IdentityError::ProbeFailed(message.to_owned())
}
