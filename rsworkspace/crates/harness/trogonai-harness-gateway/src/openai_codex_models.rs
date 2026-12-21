//! OpenAI Codex subscription model catalog.

use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Map, Value};
use trogonai_harness_auth::CatalogAccess;
use trogonai_harness_auth::chatgpt_oauth::extract_account_id;
use trogonai_harness_host::Tracer;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpTransport, ResponseBody};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_types::CredentialSource;
use trogonai_harness_types::{Credential, HttpStatus, ModelId, ProviderId, ReasoningEffort};

use crate::bounded::{BoundedFailureError, cancellation, run_bounded};
use crate::endpoint::GatewayEndpoint;
use crate::model_catalog::{
    CatalogEntry, CatalogFailureError, CatalogRequest, CatalogSource, FailureCategory, failure_for_http_status,
};
use crate::provider::USER_AGENT;
use crate::provider_version_lookup::{ProviderVersionOverrides, resolve_online};
use crate::provider_versions::{Provider, ProviderVersionError, REFRESH_INTERVAL};

mod constants;
pub use constants::{CODEX_MODELS_URL_ENV, REVIEWER_MODEL, TITLE_MODEL};
use constants::{DEFAULT_MODELS_ENDPOINT, FETCH_TIMEOUT, MAX_CATALOG_BYTES, MAX_CATALOG_MODELS, MAX_MODEL_ID_BYTES};

/// Optional end-to-end overrides passed in by the embedder.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodexModelCatalogOverrides<'a> {
    /// A loopback URL to ask instead of the upstream endpoint.
    pub models_url: Option<&'a str>,
    /// A fixed client version, when the run names one.
    pub client_version: Option<&'a str>,
}

/// Fetches the Codex subscription model catalog over HTTP.
pub struct CodexModelCatalog<'a, T> {
    http: &'a T,
    timer: &'a dyn Timer,
    cancel: &'a CancelToken,
    overrides: CodexModelCatalogOverrides<'a>,
    home: Option<&'a PrivateStore>,
    now_ms: i64,
    tracer: &'a Tracer,
}

impl<'a, T> CodexModelCatalog<'a, T> {
    /// Builds a catalog source against `http`.
    #[must_use]
    pub fn new(
        http: &'a T,
        timer: &'a dyn Timer,
        cancel: &'a CancelToken,
        home: Option<&'a PrivateStore>,
        now_ms: i64,
        tracer: &'a Tracer,
    ) -> Self {
        Self {
            http,
            timer,
            cancel,
            overrides: CodexModelCatalogOverrides::default(),
            home,
            now_ms,
            tracer,
        }
    }

    /// Applies end-to-end overrides for this source.
    #[must_use]
    pub fn with_overrides(mut self, overrides: CodexModelCatalogOverrides<'a>) -> Self {
        self.overrides = overrides;
        self
    }
}

#[async_trait]
impl<T: HttpTransport> CatalogSource for CodexModelCatalog<'_, T> {
    async fn fetch(&self, request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        let auth = catalog_request_auth(request.access).ok_or(CatalogFailureError {
            category: FailureCategory::Authentication,
            http_status: Some(HttpStatus::new(401)),
            retryable: false,
        })?;

        let mut account_id = auth.account_id.map(str::to_owned);
        if account_id.is_none()
            && let Some(credential) = auth.credential
        {
            account_id = match extract_account_id(credential.expose()) {
                Ok(id) => Some(id),
                Err(_) => {
                    return Err(CatalogFailureError {
                        category: FailureCategory::Authentication,
                        http_status: Some(HttpStatus::new(401)),
                        retryable: false,
                    });
                }
            };
        }

        let version = if auth.credential.is_some() {
            match resolve_online(
                self.http,
                self.timer,
                self.cancel,
                Provider::Codex,
                ProviderVersionOverrides {
                    client_version: self.overrides.client_version,
                    version_url: None,
                },
                self.home,
                self.now_ms,
                Some(FETCH_TIMEOUT),
                self.tracer,
            )
            .await
            {
                Ok(version) => Some(version),
                Err(ProviderVersionError::Cancelled) => {
                    return Err(CatalogFailureError::new(FailureCategory::Cancellation));
                }
                Err(ProviderVersionError::Unavailable) => {
                    return Err(CatalogFailureError {
                        category: FailureCategory::Transport,
                        http_status: None,
                        retryable: true,
                    });
                }
            }
        } else {
            None
        };

        let url = models_url(self.overrides.models_url, version.as_ref())
            .map_err(|_| CatalogFailureError::new(FailureCategory::Runtime))?;

        let cancelled = cancellation(self.cancel, self.timer);
        let timed_out = self.timer.sleep(FETCH_TIMEOUT);
        let sending = fetch_catalog(self.http, &url, auth.credential, account_id.as_deref());

        let response = match run_bounded(self.cancel, cancelled, timed_out, sending).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => return Err(catalog_fetch_failure(error)),
            Err(BoundedFailureError::Cancelled) => {
                return Err(CatalogFailureError::new(FailureCategory::Cancellation));
            }
            Err(BoundedFailureError::TimedOut) => {
                return Err(CatalogFailureError {
                    category: FailureCategory::Transport,
                    http_status: None,
                    retryable: true,
                });
            }
        };

        if !response.status.is_ok() {
            return Err(failure_for_http_status(response.status));
        }

        let catalog = parse_codex_catalog(&response.body).map_err(|_| CatalogFailureError {
            category: FailureCategory::MalformedResponse,
            http_status: Some(HttpStatus::new(200)),
            retryable: false,
        })?;

        if !catalog.iter().any(|entry| entry.id.as_str() == REVIEWER_MODEL) {
            return Err(CatalogFailureError {
                category: FailureCategory::MalformedResponse,
                http_status: Some(HttpStatus::new(200)),
                retryable: false,
            });
        }

        Ok(catalog)
    }

    fn provider_id(&self) -> ProviderId {
        ProviderId::Codex
    }

    fn refresh_interval(&self) -> Option<Duration> {
        Some(REFRESH_INTERVAL)
    }
}

struct CatalogRequestAuth<'a> {
    credential: Option<&'a Credential>,
    account_id: Option<&'a str>,
}

fn catalog_request_auth(access: CatalogAccess<'_>) -> Option<CatalogRequestAuth<'_>> {
    match access {
        CatalogAccess::HostManaged => Some(CatalogRequestAuth {
            credential: None,
            account_id: None,
        }),
        CatalogAccess::PublicOnly(_) => None,
        CatalogAccess::Authenticated {
            source: CredentialSource::ChatgptSubscription,
            credential,
            ..
        } => Some(CatalogRequestAuth {
            credential: Some(credential),
            account_id: access.account_id(),
        }),
        CatalogAccess::Authenticated { .. } => None,
    }
}

struct CatalogHttpResponse {
    status: HttpStatus,
    body: String,
}

async fn fetch_catalog<T: HttpTransport>(
    http: &T,
    url: &str,
    credential: Option<&Credential>,
    account_id: Option<&str>,
) -> Result<CatalogHttpResponse, HttpError> {
    let mut request = HttpRequest::get(url)
        .header("user-agent", USER_AGENT)
        .header("accept", "application/json")
        .header("originator", "trogonai")
        .unredirected();
    if let Some(credential) = credential {
        request = request.header("authorization", format!("Bearer {}", credential.expose()));
    }
    if let Some(account_id) = account_id {
        request = request.header("chatgpt-account-id", account_id);
    }

    let response = http.send(request).await?;
    let body = read_body(response.body, MAX_CATALOG_BYTES).await?;
    if body.len() > MAX_CATALOG_BYTES {
        return Err(HttpError::Transport {
            message: "the Codex catalog answer was larger than trogonai will read".to_owned(),
            possibly_delivered: false,
        });
    }
    Ok(CatalogHttpResponse {
        status: HttpStatus::new(response.status),
        body,
    })
}

async fn read_body(mut body: ResponseBody, limit: usize) -> Result<String, HttpError> {
    let mut collected = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if collected.len() + chunk.len() > limit + 1 {
            return Err(HttpError::Transport {
                message: "the Codex catalog answer was larger than trogonai will read".to_owned(),
                possibly_delivered: false,
            });
        }
        collected.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&collected).into_owned())
}

fn catalog_fetch_failure(error: HttpError) -> CatalogFailureError {
    let category = match error {
        HttpError::Cancelled => FailureCategory::Cancellation,
        HttpError::Timeout | HttpError::StreamStalled | HttpError::Transport { .. } | HttpError::InvalidRequest(_) => {
            FailureCategory::Transport
        }
    };
    CatalogFailureError {
        category,
        http_status: None,
        retryable: matches!(
            error,
            HttpError::Timeout | HttpError::StreamStalled | HttpError::Transport { .. }
        ),
    }
}

/// Builds the models URL, optionally appending a resolved client version.
///
/// # Errors
///
/// When an end-to-end override names a non-loopback URL.
pub fn models_url(
    override_url: Option<&str>,
    version: Option<&trogonai_harness_upgrade::Version>,
) -> Result<String, ModelsUrlError> {
    let base = if let Some(raw) = override_url {
        GatewayEndpoint::from_override(raw)
            .ok_or(ModelsUrlError::InvalidE2EEndpoint)?
            .origin()
            .to_owned()
    } else {
        DEFAULT_MODELS_ENDPOINT.to_owned()
    };
    let Some(version) = version else {
        return Ok(base);
    };
    let separator = if base.contains('?') { '&' } else { '?' };
    Ok(format!("{base}{separator}client_version={}", version.as_str()))
}

/// Why a Codex models URL could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ModelsUrlError {
    /// An end-to-end override was not a loopback HTTP URL.
    #[error("the end-to-end Codex models URL must be loopback HTTP")]
    InvalidE2EEndpoint,
}

/// Why a Codex catalog body could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum ParseCodexCatalogError {
    #[error("the Codex catalog body is not a catalog")]
    Invalid,
}

fn parse_codex_catalog(json_text: &str) -> Result<Vec<CatalogEntry>, ParseCodexCatalogError> {
    let parsed: Value = serde_json::from_str(json_text).map_err(|_| ParseCodexCatalogError::Invalid)?;
    let object = parsed.as_object().ok_or(ParseCodexCatalogError::Invalid)?;
    let models = object
        .get("models")
        .and_then(Value::as_array)
        .ok_or(ParseCodexCatalogError::Invalid)?;
    if models.len() > MAX_CATALOG_MODELS {
        return Err(ParseCodexCatalogError::Invalid);
    }

    let mut catalog = Vec::new();
    for value in models {
        let object = value.as_object().ok_or(ParseCodexCatalogError::Invalid)?;
        let visibility = required_string(object, "visibility")?;
        let supported = required_bool(object, "supported_in_api")?;
        if !supported || visibility != "list" {
            continue;
        }

        let slug = required_string(object, "slug")?;
        validate_model_id(slug)?;
        let id = ModelId::new(slug).map_err(|_| ParseCodexCatalogError::Invalid)?;
        let reasoning_efforts = reasoning_efforts(object)?;
        let context_window = optional_positive_u32(object, "context_window")?;
        let has_vision = string_array_contains(object, "input_modalities", "image")?;
        let supports_fast = string_array_contains(object, "additional_speed_tiers", "fast")?;

        catalog.push(CatalogEntry {
            name: object
                .get("display_name")
                .and_then(Value::as_str)
                .and_then(crate::model_catalog::ModelDisplayName::new),
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            id,
            model_type: "language".to_owned(),
            released: 0,
            has_tool_use: true,
            has_reasoning: !reasoning_efforts.is_empty(),
            reasoning_efforts,
            supports_fast_mode: supports_fast,
            has_vision,
            has_file_input: has_vision,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: true,
            context_window,
            max_tokens: 0,
            web_search_price: None,
        });
    }
    Ok(catalog)
}

fn reasoning_efforts(object: &Map<String, Value>) -> Result<Vec<ReasoningEffort>, ParseCodexCatalogError> {
    let Some(value) = object.get("supported_reasoning_levels") else {
        return Ok(Vec::new());
    };
    let array = value.as_array().ok_or(ParseCodexCatalogError::Invalid)?;
    if array.len() > ReasoningEffort::MAX_OPTIONS {
        return Err(ParseCodexCatalogError::Invalid);
    }
    let mut out = Vec::new();
    for entry in array {
        let object = entry.as_object().ok_or(ParseCodexCatalogError::Invalid)?;
        let effort = required_string(object, "effort")?
            .parse::<ReasoningEffort>()
            .map_err(|_| ParseCodexCatalogError::Invalid)?;
        out.push(effort);
    }
    Ok(out)
}

fn string_array_contains(
    object: &Map<String, Value>,
    key: &str,
    expected: &str,
) -> Result<bool, ParseCodexCatalogError> {
    let Some(value) = object.get(key) else {
        return Ok(false);
    };
    let array = value.as_array().ok_or(ParseCodexCatalogError::Invalid)?;
    if array.len() > 32 {
        return Err(ParseCodexCatalogError::Invalid);
    }
    for entry in array {
        let string = entry.as_str().ok_or(ParseCodexCatalogError::Invalid)?;
        if string == expected {
            return Ok(true);
        }
    }
    Ok(false)
}

fn optional_positive_u32(object: &Map<String, Value>, key: &str) -> Result<u32, ParseCodexCatalogError> {
    let Some(value) = object.get(key) else {
        return Ok(0);
    };
    if value.is_null() {
        return Ok(0);
    }
    let integer = value.as_i64().ok_or(ParseCodexCatalogError::Invalid)?;
    if integer < 0 {
        return Err(ParseCodexCatalogError::Invalid);
    }
    u32::try_from(integer).map_err(|_| ParseCodexCatalogError::Invalid)
}

fn required_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, ParseCodexCatalogError> {
    let value = object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(ParseCodexCatalogError::Invalid)?;
    Ok(value)
}

fn required_bool(object: &Map<String, Value>, key: &str) -> Result<bool, ParseCodexCatalogError> {
    object
        .get(key)
        .and_then(Value::as_bool)
        .ok_or(ParseCodexCatalogError::Invalid)
}

fn validate_model_id(id: &str) -> Result<(), ParseCodexCatalogError> {
    if id.is_empty() || id.len() > MAX_MODEL_ID_BYTES {
        return Err(ParseCodexCatalogError::Invalid);
    }
    if id.bytes().any(|byte| byte <= 0x20 || byte == 0x7f) {
        return Err(ParseCodexCatalogError::Invalid);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
