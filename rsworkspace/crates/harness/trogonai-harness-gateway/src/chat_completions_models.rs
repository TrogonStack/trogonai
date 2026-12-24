//! Which models an OpenAI-compatible provider serves, from its
//! `GET {base_url}/models` listing.
//!
//! The listing's own shape is only `{"data": [{"id": ...}]}`. Routers that
//! serve many upstreams commonly add what each model can do; the fields read
//! here are the ones a router documents for coding agents: a display `name`,
//! a `type`, `limit.context` / `limit.input` / `limit.output`,
//! `capabilities.tools.supported`, and the media types in `modalities.input`.
//! A listing without them still names the models.

use serde_json::Value;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::http::HttpTransport;

use crate::anthropic_models::{Asking, DESCRIBE_TIMEOUT, Patience};
use crate::chat_stream_types::{
    ConfiguredModelMetadata, ConfiguredProviderSpec, ConfiguredStreamTiming, head_deadline,
};
use crate::model_catalog::{CatalogFailureError, FailureCategory};

/// Reads a `GET /models` body.
///
/// An entry whose `type` says it is not a chat model, such as an embedding
/// or image model, is left out: a turn cannot be sent to it.
///
/// # Errors
///
/// [`CatalogFailureError`] when the body is not a model listing.
pub fn parse_models_list(body: &str) -> Result<Vec<ConfiguredModelMetadata>, CatalogFailureError> {
    let malformed = || CatalogFailureError::new(FailureCategory::MalformedResponse);
    let listing: Value = serde_json::from_str(body).map_err(|_| malformed())?;
    let rows = listing.get("data").and_then(Value::as_array).ok_or_else(malformed)?;
    let mut models = Vec::with_capacity(rows.len());
    for row in rows {
        let id = row.get("id").and_then(Value::as_str).ok_or_else(malformed)?;
        let chat = row
            .get("type")
            .and_then(Value::as_str)
            .is_none_or(|kind| kind == "chat");
        if chat {
            models.push(metadata_for(id, row));
        }
    }
    Ok(models)
}

fn metadata_for(id: &str, row: &Value) -> ConfiguredModelMetadata {
    let limit = |name: &str| {
        row.get("limit")?
            .get(name)?
            .as_u64()
            .and_then(|tokens| u32::try_from(tokens).ok())
            .filter(|tokens| *tokens > 0)
    };
    // The prompt a turn sends is bounded by the input limit when the listing
    // names one apart from the whole window.
    let context_window = limit("input").or_else(|| limit("context"));
    let supports_vision = row
        .get("modalities")
        .and_then(|modalities| modalities.get("input"))
        .and_then(Value::as_array)
        .map(|inputs| {
            inputs
                .iter()
                .filter_map(Value::as_str)
                .any(|media| media == "image" || media.starts_with("image/"))
        });
    ConfiguredModelMetadata {
        id: id.to_owned(),
        context_window,
        max_output_tokens: limit("output"),
        supports_tool_use: row
            .get("capabilities")
            .and_then(|capabilities| capabilities.get("tools"))
            .and_then(|tools| tools.get("supported"))
            .and_then(Value::as_bool),
        supports_vision,
        display_name: row
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
        ..ConfiguredModelMetadata::default()
    }
}

/// Lists every chat model the provider serves.
///
/// # Errors
///
/// [`CatalogFailureError`] when the provider refuses, cannot be reached, or
/// answers with something that is not a model listing.
pub(crate) async fn list_models<T: HttpTransport>(
    transport: &T,
    timing: &ConfiguredStreamTiming,
    spec: &ConfiguredProviderSpec,
    credential: Option<&str>,
    cancel: &CancelToken,
    patience: Patience,
) -> Result<Vec<ConfiguredModelMetadata>, CatalogFailureError> {
    let asking = Asking {
        transport,
        timing,
        spec,
        options: None,
        credential,
        cancel,
    };
    let deadline = match patience {
        Patience::Command => head_deadline(timing, None),
        Patience::BeforeATurn => Some(timing.clock.elapsed().saturating_add(DESCRIBE_TIMEOUT)),
    };
    let body = asking.get(format!("{}/models", spec.base_url), deadline).await?;
    parse_models_list(&body)
}

/// Describes one model from the provider's listing.
///
/// The OpenAI-compatible listing has no agreed way to ask about one model,
/// so the whole listing is read and the model picked out of it. `None` when
/// the listing does not name it.
///
/// # Errors
///
/// [`CatalogFailureError`] when the provider refuses, cannot be reached in time,
/// or answers with something that is not a model listing.
pub(crate) async fn describe_model<T: HttpTransport>(
    transport: &T,
    timing: &ConfiguredStreamTiming,
    spec: &ConfiguredProviderSpec,
    model: &str,
    credential: Option<&str>,
    cancel: &CancelToken,
) -> Result<Option<ConfiguredModelMetadata>, CatalogFailureError> {
    Ok(
        list_models(transport, timing, spec, credential, cancel, Patience::BeforeATurn)
            .await?
            .into_iter()
            .find(|listed| listed.id == model),
    )
}

#[cfg(test)]
mod tests;
