//! Fetching a provider's release version over HTTP.

use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpTransport, ResponseBody};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_upgrade::Version;

use crate::bounded::{BoundedFailureError, cancellation, run_bounded};
use crate::endpoint::GatewayEndpoint;
use crate::provider::USER_AGENT;
use crate::provider_versions::{Provider, ProviderVersionError, ProviderVersionFetcher, parse_version, resolve};

mod constants;
pub use constants::{
    CODEX_CLIENT_VERSION_ENV, CODEX_VERSION_URL_ENV, GROK_CLIENT_VERSION_ENV, GROK_VERSION_URL_ENV,
    VERSION_LOOKUP_TIMEOUT,
};
use constants::{MAX_RESPONSE_BYTES, TRACE_SCOPE};

/// Optional end-to-end overrides passed in by the embedder.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProviderVersionOverrides<'a> {
    /// A fixed client version, when the run names one.
    pub client_version: Option<&'a str>,
    /// A loopback URL to ask instead of the upstream registry.
    pub version_url: Option<&'a str>,
}

/// Resolves `provider`'s version, honouring overrides and using the profile cache.
///
/// # Errors
///
/// [`ProviderVersionError::Cancelled`] when `cancel` is already set or the HTTP
/// lookup is interrupted. [`ProviderVersionError::Unavailable`] when no version
/// can be fetched or parsed and nothing valid is cached.
#[allow(clippy::too_many_arguments)]
pub async fn resolve_online<T: HttpTransport>(
    http: &T,
    timer: &dyn Timer,
    cancel: &CancelToken,
    provider: Provider,
    overrides: ProviderVersionOverrides<'_>,
    home: Option<&PrivateStore>,
    now_ms: i64,
    outer_deadline: Option<Duration>,
    tracer: &Tracer,
) -> Result<Version, ProviderVersionError> {
    if cancel.is_cancelled() {
        return Err(ProviderVersionError::Cancelled);
    }

    if let Some(raw) = overrides.client_version {
        return parse_version(raw).ok_or(ProviderVersionError::Unavailable);
    }

    let fetcher = HttpVersionFetcher {
        http,
        timer,
        cancel,
        overrides,
        outer_deadline,
        tracer,
    };
    resolve(provider, &fetcher, home, now_ms, tracer).await
}

/// The HTTP half of a provider version lookup.
pub struct HttpVersionFetcher<'a, T> {
    http: &'a T,
    timer: &'a dyn Timer,
    cancel: &'a CancelToken,
    overrides: ProviderVersionOverrides<'a>,
    outer_deadline: Option<Duration>,
    tracer: &'a Tracer,
}

#[async_trait]
impl<T: HttpTransport> ProviderVersionFetcher for HttpVersionFetcher<'_, T> {
    async fn fetch(&self, provider: Provider) -> Result<Version, ProviderVersionError> {
        let url = lookup_url(provider, self.overrides)?;
        let mut deadline = VERSION_LOOKUP_TIMEOUT;
        if let Some(outer) = self.outer_deadline {
            deadline = deadline.min(outer);
        }

        let cancelled = cancellation(self.cancel, self.timer);
        let timed_out = self.timer.sleep(deadline);
        let sending = fetch_url(self.http, &url);

        let response = match run_bounded(self.cancel, cancelled, timed_out, sending).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                if matches!(error, HttpError::Cancelled) {
                    return Err(ProviderVersionError::Cancelled);
                }
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "provider version lookup failed provider={provider:?} err={error}"
                );
                return Err(ProviderVersionError::Unavailable);
            }
            Err(BoundedFailureError::Cancelled) => return Err(ProviderVersionError::Cancelled),
            Err(BoundedFailureError::TimedOut) => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "provider version lookup failed provider={provider:?} err=timed_out"
                );
                return Err(ProviderVersionError::Unavailable);
            }
        };

        if !response.status.is_ok() {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "provider version lookup rejected provider={provider:?} status={}",
                response.status.code()
            );
            return Err(ProviderVersionError::Unavailable);
        }

        parse_response(provider, &response.body).map_err(|error| {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "provider version metadata invalid provider={provider:?} err={error}"
            );
            ProviderVersionError::Unavailable
        })
    }
}

struct HttpVersionResponse {
    status: trogonai_harness_types::HttpStatus,
    body: String,
}

async fn fetch_url<T: HttpTransport>(http: &T, url: &str) -> Result<HttpVersionResponse, HttpError> {
    let request = HttpRequest::get(url).header("user-agent", USER_AGENT).unredirected();
    let response = http.send(request).await?;
    let body = read_body(response.body, MAX_RESPONSE_BYTES).await?;
    Ok(HttpVersionResponse {
        status: trogonai_harness_types::HttpStatus::new(response.status),
        body,
    })
}

async fn read_body(mut body: ResponseBody, limit: usize) -> Result<String, HttpError> {
    let mut collected = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if collected.len() + chunk.len() > limit {
            return Err(HttpError::Transport {
                message: "the version answer was larger than trogonai will read".to_owned(),
                possibly_delivered: false,
            });
        }
        collected.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&collected).into_owned())
}

fn lookup_url(provider: Provider, overrides: ProviderVersionOverrides<'_>) -> Result<String, ProviderVersionError> {
    if let Some(raw) = overrides.version_url {
        return GatewayEndpoint::from_override(raw)
            .map(|endpoint| endpoint.to_string())
            .ok_or(ProviderVersionError::Unavailable);
    }
    Ok(match provider {
        Provider::Codex => "https://registry.npmjs.org/@openai/codex/latest".to_owned(),
        Provider::Grok => "https://x.ai/cli/stable".to_owned(),
    })
}

/// Why a version response could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum ParseResponseError {
    #[error("the version answer was larger than trogonai will read")]
    TooLarge,
    #[error("the version answer did not name a release")]
    InvalidVersion,
}

fn parse_response(provider: Provider, body: &str) -> Result<Version, ParseResponseError> {
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(ParseResponseError::TooLarge);
    }
    match provider {
        Provider::Grok => parse_version(body).ok_or(ParseResponseError::InvalidVersion),
        Provider::Codex => {
            #[derive(serde::Deserialize)]
            struct Release {
                version: String,
            }
            let parsed: Release = serde_json::from_str(body).map_err(|_| ParseResponseError::InvalidVersion)?;
            parse_version(&parsed.version).ok_or(ParseResponseError::InvalidVersion)
        }
    }
}

#[cfg(test)]
mod tests;
