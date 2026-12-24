//! xAI Grok subscription model catalog.

use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Map, Value};
use trogonai_harness_auth::CatalogAccess;
use trogonai_harness_host::Tracer;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpTransport, ResponseBody};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_types::CredentialSource;
use trogonai_harness_types::{Credential, CredentialAccountId, HttpStatus, ModelId, ProviderId, ReasoningEffort};

use crate::bounded::{BoundedFailureError, cancellation, run_bounded};
use crate::endpoint::GatewayEndpoint;
use crate::model_catalog::{
    CatalogEntry, CatalogFailureError, CatalogRequest, CatalogSource, FailureCategory, failure_for_http_status,
};
use crate::provider::USER_AGENT;
use crate::provider_version_lookup::{ProviderVersionOverrides, resolve_online};
use crate::provider_versions::{Provider, ProviderVersionError, REFRESH_INTERVAL};

mod constants;
use constants::{
    DEFAULT_MODALITIES_ENDPOINT, DEFAULT_MODELS_ENDPOINT, FETCH_TIMEOUT, MAX_CATALOG_BYTES, MAX_CATALOG_MODELS,
    MAX_MODEL_ID_BYTES,
};
pub use constants::{GROK_MODALITIES_URL_ENV, GROK_MODELS_URL_ENV, TITLE_MODEL};

/// Optional end-to-end overrides passed in by the embedder.
#[derive(Debug, Clone, Copy, Default)]
pub struct GrokModelCatalogOverrides<'a> {
    /// A loopback URL to ask for subscription models instead of the upstream endpoint.
    pub models_url: Option<&'a str>,
    /// A loopback URL to ask for modality metadata instead of the upstream endpoint.
    pub modalities_url: Option<&'a str>,
    /// A fixed client version, when the run names one.
    pub client_version: Option<&'a str>,
}

/// Fetches the Grok subscription model catalog over HTTP.
pub struct GrokModelCatalog<'a, T> {
    http: &'a T,
    timer: &'a dyn Timer,
    cancel: &'a CancelToken,
    overrides: GrokModelCatalogOverrides<'a>,
    home: Option<&'a PrivateStore>,
    now_ms: i64,
    tracer: &'a Tracer,
}

impl<'a, T> GrokModelCatalog<'a, T> {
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
            overrides: GrokModelCatalogOverrides::default(),
            home,
            now_ms,
            tracer,
        }
    }

    /// Applies end-to-end overrides for this source.
    #[must_use]
    pub fn with_overrides(mut self, overrides: GrokModelCatalogOverrides<'a>) -> Self {
        self.overrides = overrides;
        self
    }
}

#[async_trait]
impl<T: HttpTransport> CatalogSource for GrokModelCatalog<'_, T> {
    async fn fetch(&self, request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        let auth = catalog_request_auth(request.access).ok_or(CatalogFailureError {
            category: FailureCategory::Authentication,
            http_status: Some(HttpStatus::new(401)),
            retryable: false,
        })?;

        if let Some(account_id) = auth.account_id
            && CredentialAccountId::parse(account_id).is_err()
        {
            return Err(CatalogFailureError {
                category: FailureCategory::Authentication,
                http_status: Some(HttpStatus::new(401)),
                retryable: false,
            });
        }

        let models_url = subscription_models_url(self.overrides.models_url)
            .map_err(|_| CatalogFailureError::new(FailureCategory::Runtime))?;
        let modalities_url = modalities_url(self.overrides.modalities_url)
            .map_err(|_| CatalogFailureError::new(FailureCategory::Runtime))?;

        let version = if auth.include_subscription_headers {
            match resolve_online(
                self.http,
                self.timer,
                self.cancel,
                Provider::Grok,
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
                    return Err(catalog_fetch_failure(CatalogBodyError::Http(HttpError::Transport {
                        message: "grok version lookup failed".to_owned(),
                        possibly_delivered: false,
                    })));
                }
            }
        } else {
            None
        };

        let cancelled = cancellation(self.cancel, self.timer);
        let timed_out = self.timer.sleep(FETCH_TIMEOUT);

        let subscription = {
            let sending = fetch_catalog_response(
                self.http,
                &models_url,
                auth.credential,
                auth.account_id,
                auth.include_subscription_headers,
                version.as_ref(),
            );
            match run_bounded(self.cancel, cancelled, timed_out, sending).await {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => return Err(catalog_fetch_failure(error)),
                Err(BoundedFailureError::Cancelled) => {
                    return Err(CatalogFailureError::new(FailureCategory::Cancellation));
                }
                Err(BoundedFailureError::TimedOut) => {
                    return Err(catalog_fetch_failure(CatalogBodyError::Http(HttpError::Timeout)));
                }
            }
        };

        if !subscription.status.is_ok() {
            return Err(failure_for_http_status(subscription.status));
        }

        let mut catalog = parse_grok_catalog(&subscription.body, None).map_err(|_| CatalogFailureError {
            category: FailureCategory::MalformedResponse,
            http_status: Some(HttpStatus::new(200)),
            retryable: false,
        })?;

        let cancelled = cancellation(self.cancel, self.timer);
        let timed_out = self.timer.sleep(FETCH_TIMEOUT);
        let modalities = {
            let sending = fetch_catalog_response(self.http, &modalities_url, auth.credential, None, false, None);
            match run_bounded(self.cancel, cancelled, timed_out, sending).await {
                Ok(Ok(response)) => response,
                Ok(Err(CatalogBodyError::Http(HttpError::Cancelled))) | Err(BoundedFailureError::Cancelled) => {
                    return Err(CatalogFailureError::new(FailureCategory::Cancellation));
                }
                Ok(Err(_)) | Err(BoundedFailureError::TimedOut) => {
                    return Ok(catalog);
                }
            }
        };

        if modalities.status.is_ok() {
            enrich_modalities(&mut catalog, &modalities.body);
        }
        Ok(catalog)
    }

    fn provider_id(&self) -> ProviderId {
        ProviderId::Grok
    }

    fn refresh_interval(&self) -> Option<Duration> {
        Some(REFRESH_INTERVAL)
    }
}

struct GrokCatalogRequestAuth<'a> {
    credential: Option<&'a Credential>,
    account_id: Option<&'a str>,
    include_subscription_headers: bool,
}

fn catalog_request_auth(access: CatalogAccess<'_>) -> Option<GrokCatalogRequestAuth<'_>> {
    match access {
        CatalogAccess::HostManaged => Some(GrokCatalogRequestAuth {
            credential: None,
            account_id: None,
            include_subscription_headers: false,
        }),
        CatalogAccess::PublicOnly(_) => None,
        CatalogAccess::Authenticated { source, credential, .. }
            if source == CredentialSource::GrokSubscription && access.account_id().is_some() =>
        {
            Some(GrokCatalogRequestAuth {
                credential: Some(credential),
                account_id: access.account_id(),
                include_subscription_headers: true,
            })
        }
        CatalogAccess::Authenticated { .. } => None,
    }
}

struct CatalogHttpResponse {
    status: HttpStatus,
    body: String,
}

async fn fetch_catalog_response<T: HttpTransport>(
    http: &T,
    url: &str,
    credential: Option<&Credential>,
    account_id: Option<&str>,
    include_subscription_headers: bool,
    client_version: Option<&trogonai_harness_upgrade::Version>,
) -> Result<CatalogHttpResponse, CatalogBodyError> {
    let mut request = HttpRequest::get(url)
        .header("user-agent", USER_AGENT)
        .header("accept", "application/json")
        .unredirected();
    if let Some(credential) = credential {
        request = request.header("authorization", format!("Bearer {}", credential.expose()));
    }
    if include_subscription_headers {
        request = request.header("X-XAI-Token-Auth", "xai-grok-cli");
    }
    if let Some(account_id) = account_id {
        request = request.header("x-userid", account_id);
    }
    if let Some(version) = client_version {
        request = request.header("x-grok-client-version", version.as_str());
        request = request.header("x-grok-client-identifier", "trogonai");
    }

    let response = http.send(request).await.map_err(CatalogBodyError::Http)?;
    let body = read_body(response.body, MAX_CATALOG_BYTES)
        .await
        .map_err(CatalogBodyError::Http)?;
    validate_catalog_body_size(body.len()).map_err(|_| CatalogBodyError::TooLarge)?;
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
                message: "the Grok catalog answer was larger than trogonai will read".to_owned(),
                possibly_delivered: false,
            });
        }
        collected.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&collected).into_owned())
}

fn validate_catalog_body_size(size: usize) -> Result<(), HttpError> {
    if size > MAX_CATALOG_BYTES {
        return Err(HttpError::Transport {
            message: "the Grok catalog answer was larger than trogonai will read".to_owned(),
            possibly_delivered: false,
        });
    }
    Ok(())
}

fn catalog_fetch_failure(error: CatalogBodyError) -> CatalogFailureError {
    match error {
        CatalogBodyError::TooLarge => CatalogFailureError {
            category: FailureCategory::MalformedResponse,
            http_status: None,
            retryable: false,
        },
        CatalogBodyError::Http(http_error) => {
            let category = match http_error {
                HttpError::Cancelled => FailureCategory::Cancellation,
                HttpError::Timeout
                | HttpError::StreamStalled
                | HttpError::Transport { .. }
                | HttpError::InvalidRequest(_) => FailureCategory::Transport,
            };
            CatalogFailureError {
                category,
                http_status: None,
                retryable: matches!(
                    http_error,
                    HttpError::Timeout | HttpError::StreamStalled | HttpError::Transport { .. }
                ),
            }
        }
    }
}

enum CatalogBodyError {
    Http(HttpError),
    TooLarge,
}

/// Why a Grok catalog URL could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GrokCatalogUrlError {
    /// An end-to-end override was not a loopback HTTP URL.
    #[error("the end-to-end Grok catalog URL must be loopback HTTP")]
    InvalidE2EEndpoint,
}

fn subscription_models_url(override_url: Option<&str>) -> Result<String, GrokCatalogUrlError> {
    if let Some(raw) = override_url {
        return GatewayEndpoint::from_override(raw)
            .ok_or(GrokCatalogUrlError::InvalidE2EEndpoint)
            .map(|endpoint| endpoint.origin().to_owned());
    }
    Ok(DEFAULT_MODELS_ENDPOINT.to_owned())
}

fn modalities_url(override_url: Option<&str>) -> Result<String, GrokCatalogUrlError> {
    if let Some(raw) = override_url {
        return GatewayEndpoint::from_override(raw)
            .ok_or(GrokCatalogUrlError::InvalidE2EEndpoint)
            .map(|endpoint| endpoint.origin().to_owned());
    }
    Ok(DEFAULT_MODALITIES_ENDPOINT.to_owned())
}

/// Why a Grok catalog body could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum ParseGrokCatalogError {
    #[error("the Grok catalog body is not a catalog")]
    Invalid,
}

fn parse_grok_catalog(
    subscription_json: &str,
    modalities_json: Option<&str>,
) -> Result<Vec<CatalogEntry>, ParseGrokCatalogError> {
    let subscription: Value = serde_json::from_str(subscription_json).map_err(|_| ParseGrokCatalogError::Invalid)?;
    let subscription_object = subscription.as_object().ok_or(ParseGrokCatalogError::Invalid)?;
    let subscription_models = subscription_object
        .get("data")
        .and_then(Value::as_array)
        .ok_or(ParseGrokCatalogError::Invalid)?;
    validate_catalog_model_count(subscription_models.len())?;

    let mut catalog = Vec::new();
    for value in subscription_models {
        let object = value.as_object().ok_or(ParseGrokCatalogError::Invalid)?;
        let api_backend = required_string(object, "api_backend")?;
        if api_backend != "responses" {
            continue;
        }
        let raw_id = required_string(object, "model")?;
        validate_model_id(raw_id)?;
        let id = ModelId::new(raw_id).map_err(|_| ParseGrokCatalogError::Invalid)?;
        let supports_reasoning = required_bool(object, "supports_reasoning_effort")?;
        let reasoning_efforts = provider_reasoning_efforts(object)?;
        if supports_reasoning == reasoning_efforts.is_empty() {
            return Err(ParseGrokCatalogError::Invalid);
        }
        let context_window = required_positive_u32(object, "context_window")?;
        let max_output_tokens = optional_positive_u32(object, "max_completion_tokens")?;

        catalog.push(CatalogEntry {
            name: object
                .get("name")
                .and_then(Value::as_str)
                .and_then(crate::model_catalog::ModelDisplayName::new),
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            id,
            model_type: "language".to_owned(),
            released: 0,
            has_tool_use: true,
            has_reasoning: supports_reasoning,
            reasoning_efforts,
            supports_fast_mode: false,
            has_vision: false,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: true,
            context_window,
            max_tokens: max_output_tokens,
            web_search_price: None,
        });
    }
    if let Some(modalities_json) = modalities_json {
        enrich_modalities(&mut catalog, modalities_json);
    }
    Ok(catalog)
}

enum ModelModality {
    NonTextOutput,
    Text { has_vision: bool },
}

fn enrich_modalities(catalog: &mut Vec<CatalogEntry>, modalities_json: &str) {
    let Ok(modalities) = serde_json::from_str::<Value>(modalities_json) else {
        return;
    };
    let Some(models) = modalities.get("models").and_then(Value::as_array) else {
        return;
    };
    if validate_catalog_model_count(models.len()).is_err() {
        return;
    }
    catalog.retain_mut(|entry| {
        let Some(modality) = find_modality_model(models, entry.id.as_str())
            .ok()
            .flatten()
            .and_then(|object| model_modality(object).ok())
        else {
            return true;
        };
        match modality {
            ModelModality::NonTextOutput => false,
            ModelModality::Text { has_vision } => {
                entry.has_vision = has_vision;
                entry.has_file_input = has_vision;
                true
            }
        }
    });
}

fn model_modality(object: &Map<String, Value>) -> Result<ModelModality, ParseGrokCatalogError> {
    let has_vision = string_array_contains(object, "input_modalities", "image")?;
    if string_array_contains(object, "output_modalities", "text")? {
        Ok(ModelModality::Text { has_vision })
    } else {
        Ok(ModelModality::NonTextOutput)
    }
}

fn provider_reasoning_efforts(object: &Map<String, Value>) -> Result<Vec<ReasoningEffort>, ParseGrokCatalogError> {
    let value = object.get("reasoning_efforts").ok_or(ParseGrokCatalogError::Invalid)?;
    let array = value.as_array().ok_or(ParseGrokCatalogError::Invalid)?;
    if array.len() > ReasoningEffort::MAX_OPTIONS {
        return Err(ParseGrokCatalogError::Invalid);
    }
    let mut out = Vec::new();
    for entry in array {
        let object = entry.as_object().ok_or(ParseGrokCatalogError::Invalid)?;
        let raw_effort = required_string(object, "value")?;
        let effort = raw_effort
            .parse::<ReasoningEffort>()
            .map_err(|_| ParseGrokCatalogError::Invalid)?;
        if effort.is_default() {
            return Err(ParseGrokCatalogError::Invalid);
        }
        if out.iter().any(|existing| existing == &effort) {
            return Err(ParseGrokCatalogError::Invalid);
        }
        out.push(effort);
    }
    Ok(out)
}

fn find_modality_model<'a>(
    models: &'a [Value],
    model_id: &str,
) -> Result<Option<&'a Map<String, Value>>, ParseGrokCatalogError> {
    for value in models {
        let object = value.as_object().ok_or(ParseGrokCatalogError::Invalid)?;
        let candidate = required_string(object, "id")?;
        validate_model_id(candidate)?;
        if candidate == model_id {
            return Ok(Some(object));
        }
    }
    Ok(None)
}

fn string_array_contains(
    object: &Map<String, Value>,
    key: &str,
    expected: &str,
) -> Result<bool, ParseGrokCatalogError> {
    let value = object.get(key).ok_or(ParseGrokCatalogError::Invalid)?;
    let array = value.as_array().ok_or(ParseGrokCatalogError::Invalid)?;
    if array.len() > 32 {
        return Err(ParseGrokCatalogError::Invalid);
    }
    for entry in array {
        entry.as_str().ok_or(ParseGrokCatalogError::Invalid)?;
    }
    Ok(array.iter().any(|entry| entry.as_str() == Some(expected)))
}

fn required_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, ParseGrokCatalogError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(ParseGrokCatalogError::Invalid)
}

fn required_bool(object: &Map<String, Value>, key: &str) -> Result<bool, ParseGrokCatalogError> {
    object
        .get(key)
        .and_then(Value::as_bool)
        .ok_or(ParseGrokCatalogError::Invalid)
}

fn required_positive_u32(object: &Map<String, Value>, key: &str) -> Result<u32, ParseGrokCatalogError> {
    let integer = object
        .get(key)
        .and_then(Value::as_i64)
        .ok_or(ParseGrokCatalogError::Invalid)?;
    if integer <= 0 {
        return Err(ParseGrokCatalogError::Invalid);
    }
    u32::try_from(integer).map_err(|_| ParseGrokCatalogError::Invalid)
}

fn optional_positive_u32(object: &Map<String, Value>, key: &str) -> Result<u32, ParseGrokCatalogError> {
    let Some(value) = object.get(key) else {
        return Ok(0);
    };
    if value.is_null() {
        return Ok(0);
    }
    let integer = value.as_i64().ok_or(ParseGrokCatalogError::Invalid)?;
    if integer <= 0 {
        return Err(ParseGrokCatalogError::Invalid);
    }
    u32::try_from(integer).map_err(|_| ParseGrokCatalogError::Invalid)
}

fn validate_model_id(id: &str) -> Result<(), ParseGrokCatalogError> {
    if id.is_empty() || id.len() > MAX_MODEL_ID_BYTES {
        return Err(ParseGrokCatalogError::Invalid);
    }
    if id.bytes().any(|byte| byte <= 0x20 || byte == 0x7f) {
        return Err(ParseGrokCatalogError::Invalid);
    }
    Ok(())
}

fn validate_catalog_model_count(count: usize) -> Result<(), ParseGrokCatalogError> {
    if count > MAX_CATALOG_MODELS {
        return Err(ParseGrokCatalogError::Invalid);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
