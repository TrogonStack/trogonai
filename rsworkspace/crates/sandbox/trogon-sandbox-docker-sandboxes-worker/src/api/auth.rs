use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::header::HeaderValue;
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use super::{ApiError, CONTROL_TIMEOUT, bearer, json};

const DOCKER_HUB_TOKEN_ENDPOINT: &str = "https://hub.docker.com/v2/auth/token";
const TOKEN_RESPONSE_LIMIT: usize = 64 * 1024;
const MAX_CACHE_AGE: Duration = Duration::from_secs(300);
const MAX_EXPIRY_MARGIN: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub(super) enum ManagementAuthentication {
    Pat(Arc<DockerPatAuthentication>),
    #[cfg(test)]
    Fixture(HeaderValue),
}

impl ManagementAuthentication {
    pub(super) fn docker_pat(identifier: &str, secret: &str) -> Result<Self, ApiError> {
        let endpoint = Url::parse(DOCKER_HUB_TOKEN_ENDPOINT).map_err(|_| ApiError::InvalidOrigin)?;
        Self::pat(endpoint, identifier, secret)
    }

    fn pat(endpoint: Url, identifier: &str, secret: &str) -> Result<Self, ApiError> {
        if identifier.is_empty() || identifier.chars().any(char::is_whitespace) {
            return Err(ApiError::InvalidCredential);
        }
        if secret.is_empty() || !secret.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(ApiError::InvalidCredential);
        }
        Ok(Self::Pat(Arc::new(DockerPatAuthentication {
            endpoint,
            identifier: identifier.to_owned(),
            secret: Zeroizing::new(secret.to_owned()),
            cache: Mutex::new(None),
        })))
    }

    #[cfg(test)]
    pub(super) fn pat_fixture(endpoint: Url, identifier: &str, secret: &str) -> Result<Self, ApiError> {
        Self::pat(endpoint, identifier, secret)
    }

    pub(super) async fn access_token(&self, client: &Client) -> Result<HeaderValue, ApiError> {
        match self {
            Self::Pat(auth) => auth.access_token(client).await,
            #[cfg(test)]
            Self::Fixture(value) => Ok(value.clone()),
        }
    }

    pub(super) async fn invalidate(&self, rejected_value: &HeaderValue) {
        match self {
            Self::Pat(auth) => auth.invalidate(rejected_value).await,
            #[cfg(test)]
            Self::Fixture(_) => {}
        }
    }
}

pub(super) struct DockerPatAuthentication {
    endpoint: Url,
    identifier: String,
    secret: Zeroizing<String>,
    cache: Mutex<Option<CachedAccessToken>>,
}

struct CachedAccessToken {
    value: HeaderValue,
    refresh_at: Instant,
}

#[derive(Serialize)]
struct TokenRequest<'a> {
    identifier: &'a str,
    secret: &'a str,
}

#[derive(Deserialize)]
struct AccessTokenResponse {
    access_token: String,
}

#[derive(Deserialize)]
struct JwtExpiry {
    exp: u64,
}

impl DockerPatAuthentication {
    async fn access_token(&self, client: &Client) -> Result<HeaderValue, ApiError> {
        let mut cache = self.cache.lock().await;
        if let Some(token) = &*cache
            && token.refresh_at > Instant::now()
        {
            return Ok(token.value.clone());
        }
        let token = self.exchange(client).await?;
        let value = token.value.clone();
        *cache = Some(token);
        Ok(value)
    }

    async fn invalidate(&self, rejected_value: &HeaderValue) {
        let mut cache = self.cache.lock().await;
        if cache.as_ref().is_some_and(|current| current.value == *rejected_value) {
            *cache = None;
        }
    }

    async fn exchange(&self, client: &Client) -> Result<CachedAccessToken, ApiError> {
        let response = client
            .post(self.endpoint.clone())
            .timeout(CONTROL_TIMEOUT)
            .json(&TokenRequest {
                identifier: &self.identifier,
                secret: &self.secret,
            })
            .send()
            .await
            .map_err(|_| ApiError::TokenExchangeTransport)?;
        if response.status() != StatusCode::OK {
            return Err(ApiError::TokenExchangeHttp(response.status()));
        }

        let response: AccessTokenResponse = json(response, TOKEN_RESPONSE_LIMIT)
            .await
            .map_err(|_| ApiError::TokenExchangeResponse)?;
        let token = Zeroizing::new(response.access_token);
        let unix_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ApiError::TokenExchangeResponse)?;
        let refresh_in = refresh_in(&token, unix_time)?;
        Ok(CachedAccessToken {
            value: bearer(&token).map_err(|_| ApiError::TokenExchangeResponse)?,
            refresh_at: Instant::now() + refresh_in,
        })
    }
}

fn refresh_in(token: &str, unix_time: Duration) -> Result<Duration, ApiError> {
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ApiError::TokenExchangeResponse);
    };
    if header.is_empty() || signature.is_empty() {
        return Err(ApiError::TokenExchangeResponse);
    }
    let claims = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| ApiError::TokenExchangeResponse)?;
    let claims: JwtExpiry = serde_json::from_slice(&claims).map_err(|_| ApiError::TokenExchangeResponse)?;
    let remaining = Duration::from_secs(claims.exp)
        .checked_sub(unix_time)
        .filter(|remaining| !remaining.is_zero())
        .ok_or(ApiError::TokenExchangeResponse)?;
    let margin = (remaining / 5).min(MAX_EXPIRY_MARGIN);
    Ok((remaining - margin).min(MAX_CACHE_AGE))
}
