//! The single bounded HTTPS transport for the reviewed Linear identity query.

use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HeaderValue};
use serde_json::json;

use super::ports::{IdentityProviderTransport, ProviderIdentityResponse};
use super::profile::{LinearIdentityQuery, REVIEWED_LINEAR_IDENTITY_QUERY};
use super::response::MAX_IDENTITY_PROVIDER_RESPONSE_BYTES;
use trogon_connector_control::authorization_attempts::IdentityError;

pub const LINEAR_IDENTITY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const LINEAR_IDENTITY_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
const LINEAR_IDENTITY_URL: &str = "https://api.linear.app/graphql";

pub struct ReqwestLinearIdentityTransport {
    client: reqwest::Client,
}

impl ReqwestLinearIdentityTransport {
    pub fn new() -> Result<Self, IdentityError> {
        trogon_std::install_default_crypto_provider();
        let client = reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(0)
            .connect_timeout(LINEAR_IDENTITY_CONNECT_TIMEOUT)
            .timeout(LINEAR_IDENTITY_TOTAL_TIMEOUT)
            .build()
            .map_err(|_| probe_failed("could not build the Linear identity transport"))?;
        Ok(Self { client })
    }
}

impl IdentityProviderTransport for ReqwestLinearIdentityTransport {
    async fn post_graphql(
        &self,
        query: &'static LinearIdentityQuery,
        bearer: &[u8],
    ) -> Result<ProviderIdentityResponse, IdentityError> {
        if query != &REVIEWED_LINEAR_IDENTITY_QUERY {
            return Err(probe_failed("refused a non-reviewed Linear identity query"));
        }
        let mut authorization = Vec::with_capacity(bearer.len().saturating_add(7));
        authorization.extend_from_slice(b"Bearer ");
        authorization.extend_from_slice(bearer);
        let authorization = HeaderValue::from_bytes(&authorization)
            .map_err(|_| probe_failed("staged access could not form an Authorization header"))?;
        let body = serde_json::to_vec(&json!({ "query": query.document }))
            .map_err(|_| probe_failed("Linear identity query could not be encoded"))?;
        let response = self
            .client
            .post(LINEAR_IDENTITY_URL)
            .header(AUTHORIZATION, authorization)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| probe_failed("Linear identity transport failed before a response"))?;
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
            return Err(probe_failed("Linear identity response exceeded its bound"));
        }
        let mut body = Vec::new();
        let mut response = response;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| probe_failed("Linear identity response was incomplete"))?
        {
            if body.len().saturating_add(chunk.len()) > MAX_IDENTITY_PROVIDER_RESPONSE_BYTES {
                return Err(probe_failed("Linear identity response exceeded its bound"));
            }
            body.extend_from_slice(&chunk);
        }
        if body.is_empty() && status == 200 {
            return Err(probe_failed("Linear identity response had no body"));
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
