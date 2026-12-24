//! One non-tool MCP feature, asked for by the model and answered as text.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use serde::Serialize;
use serde_json::Value;
use trogonai_harness_mcp::access_policy::Target;
use trogonai_harness_mcp::features::common::{ProtocolError, ResourceData};
use trogonai_harness_mcp::features::completion;
use trogonai_harness_mcp::legacy_url_registry::RuntimeStatus;
use trogonai_harness_mcp::runtime::{FeatureAction, FeatureCallOptions, FeatureRequest, FeatureResult};
use trogonai_harness_mcp::server_runtime::access_guard::{AccessError, OperationAccessGuard};
use trogonai_harness_mcp::server_runtime::catalog_refresh::WatchedServer;
use trogonai_harness_mcp::server_runtime::completion_call::{
    CompletionCall, CompletionCallError, complete_feature_argument,
};
use trogonai_harness_mcp::server_runtime::connect::ServerConnect;
use trogonai_harness_mcp::server_runtime::feature_call::{FeatureCallError, LegacyUrlAsk};
use trogonai_harness_mcp::server_runtime::feature_catalog_refresh::FeatureLimits;
use trogonai_harness_mcp::server_runtime::feature_operations::{
    FeatureOperation, FeatureOperationError, get_prompt, read_resource,
};
use trogonai_harness_mcp::server_runtime::feature_queries::{
    FeatureQuery, FeatureQueryError, ResourceListing, list_prompts, list_resources,
};
use trogonai_harness_mcp::server_runtime::feature_rendering::{
    render_completion, render_prompt_catalog, render_prompt_get, render_resource_catalog, render_resource_read,
};
use trogonai_harness_mcp::server_runtime::legacy_elicitation::LegacyElicitationHost;
use trogonai_harness_mcp::tool_image::{
    MAX_RESULT_FRAME_BYTES, MAX_TOOL_IMAGES, extract as extract_tool_images, valid_image,
};
use trogonai_harness_mcp::tool_subscription::ReaderStatus;
use trogonai_harness_types::ToolImage;

use crate::mcp_result::protocol_diagnostic;

/// Why a feature the model asked for produced no text.
#[derive(Debug, thiserror::Error)]
pub enum FeatureRunError {
    /// Servers are being discovered, so nothing can be asked of them yet.
    #[error("McpDiscoveryInProgress")]
    DiscoveryInProgress,
    /// The authority the ask was admitted under no longer reaches the server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// Listing what the server publishes failed.
    #[error(transparent)]
    Query(#[from] FeatureQueryError),
    /// Asking the server for one entry failed.
    #[error(transparent)]
    Operation(#[from] Box<FeatureOperationError>),
    /// Asking the server what an argument could be failed.
    #[error(transparent)]
    Completion(#[from] Box<CompletionCallError>),
    /// The answer is longer than the caller allows the model to be shown.
    #[error("McpFeatureOutputLimitExceeded")]
    OutputLimitExceeded,
}

impl From<FeatureOperationError> for FeatureRunError {
    fn from(error: FeatureOperationError) -> Self {
        Self::Operation(Box::new(error))
    }
}

impl From<CompletionCallError> for FeatureRunError {
    fn from(error: CompletionCallError) -> Self {
        Self::Completion(Box::new(error))
    }
}

/// Everything one feature ask reaches that is neither the server nor what is
/// being asked for.
#[derive(Clone, Copy)]
pub struct FeatureRun<'call, 'reader> {
    /// How the server is reached, and under whose authority.
    pub connect: ServerConnect<'call>,
    /// What a change subscription opened by a reconnect reports to.
    pub reader: &'reader dyn ReaderStatus,
    /// How much of a resource or prompt catalog is read.
    pub catalog_limits: FeatureLimits<'call>,
    /// How much of a completion answer is read.
    pub completion_limits: &'call completion::Limits,
    /// Set when the whole runtime is being retired.
    pub retiring: Option<&'call AtomicBool>,
    /// Where the runtime's own counters and completion registry are reached.
    pub elicitation_host: Option<&'call dyn LegacyElicitationHost>,
    /// What the runtime is doing while the ask runs.
    pub runtime: RuntimeStatus,
    /// Whether the change subscription has seen the catalog go out of date.
    pub catalog_invalidated: bool,
}

impl std::fmt::Debug for FeatureRun<'_, '_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FeatureRun")
            .field("runtime", &self.runtime)
            .field("catalog_invalidated", &self.catalog_invalidated)
            .finish_non_exhaustive()
    }
}

/// Asks the server for what the model wanted and renders the answer.
///
/// # Errors
///
/// Returns [`FeatureRunError`] when the server cannot be asked or when the
/// rendered answer is longer than the caller allows. Absent feature
/// capabilities are reported to the model as an unsupported response.
pub async fn call_feature_for_model<'reader>(
    watched: &mut WatchedServer<'reader>,
    claimed: &mut HashSet<String>,
    request: FeatureRequest<'_>,
    options: FeatureCallOptions<'_>,
    ask: &mut dyn LegacyUrlAsk,
    run: FeatureRun<'_, 'reader>,
) -> Result<FeatureResult, FeatureRunError> {
    if run.runtime.discovering {
        return Err(FeatureRunError::DiscoveryInProgress);
    }
    let mut guard = OperationAccessGuard::new(options.access, run.connect.access.runtime_generation).await?;
    let target = Target::FeatureServer(request.server_name);
    guard.authorize(target)?;

    let mut images = Vec::new();
    let output: Result<String, FeatureRunError> = async {
        Ok(match request.action {
            FeatureAction::ResourceList | FeatureAction::ResourceTemplates => {
                let listing = if request.action == FeatureAction::ResourceTemplates {
                    ResourceListing::Templates
                } else {
                    ResourceListing::Concrete
                };
                let result = list_resources(
                    &mut watched.server,
                    listing,
                    &mut watched.subscription,
                    claimed,
                    query(run),
                )
                .await?;
                render_resource_catalog(request.action, request.server_name, &result)
            }
            FeatureAction::ResourceRead => {
                match read_resource(watched, request.identity, claimed, ask, operation(run, options)).await {
                    Ok(result) => {
                        images = resource_images(&result.contents);
                        render_resource_read(&result)
                    }
                    Err(error) => refusal_or(error)?,
                }
            }
            FeatureAction::PromptList => {
                let result = list_prompts(&mut watched.server, &mut watched.subscription, claimed, query(run)).await?;
                render_prompt_catalog(request.server_name, &result)
            }
            FeatureAction::PromptGet => {
                match get_prompt(
                    watched,
                    request.identity,
                    request.arguments_json,
                    claimed,
                    ask,
                    operation(run, options),
                )
                .await
                {
                    Ok(result) => {
                        images = prompt_images(&result.messages);
                        render_prompt_get(&result)
                    }
                    Err(error) => refusal_or(error)?,
                }
            }
            FeatureAction::PromptComplete | FeatureAction::ResourceComplete => {
                let reference = if request.action == FeatureAction::PromptComplete {
                    completion::Reference::Prompt(request.identity)
                } else {
                    completion::Reference::ResourceTemplate(request.identity)
                };
                let argument = completion::Argument {
                    name: request.argument_name,
                    value: request.value,
                };
                let context: Vec<completion::Argument<'_>> = request
                    .context_arguments
                    .iter()
                    .map(|argument| completion::Argument {
                        name: argument.name,
                        value: argument.value,
                    })
                    .collect();
                let result = complete_feature_argument(
                    &mut watched.server,
                    reference,
                    argument,
                    &context,
                    &mut watched.subscription,
                    claimed,
                    completion_call(run),
                )
                .await?;
                render_completion(request.action, &request, &result)
            }
        })
    }
    .await;
    let model_output = match output {
        Ok(output) => output,
        Err(error) => {
            let Some(feature) = unsupported_feature(&error) else {
                return Err(error);
            };
            unsupported_feature_output(&request, feature)
        }
    };

    if model_output.len() > options.output_limit_bytes {
        return Err(FeatureRunError::OutputLimitExceeded);
    }
    guard.refresh_and_authorize(target).await?;
    Ok(FeatureResult { model_output, images })
}

/// What the model is told when the server does not offer the feature it asked for.
#[derive(Serialize)]
struct UnsupportedFeature<'a> {
    unsupported: bool,
    server: &'a str,
    action: &'static str,
    message: String,
}

#[expect(clippy::expect_used, reason = "a payload of strings and booleans always serializes")]
fn unsupported_feature_output(request: &FeatureRequest<'_>, feature: &str) -> String {
    serde_json::to_value(UnsupportedFeature {
        unsupported: true,
        server: request.server_name,
        action: request.action.label(),
        message: format!("This server does not support {feature}. Choose a supported action or another server."),
    })
    .expect("a notice of strings always serializes")
    .to_string()
}

fn unsupported_feature(error: &FeatureRunError) -> Option<&'static str> {
    match error {
        FeatureRunError::Query(FeatureQueryError::ResourcesUnsupported) => Some("resources"),
        FeatureRunError::Query(FeatureQueryError::PromptsUnsupported) => Some("prompts"),
        FeatureRunError::Operation(error) => match error.as_ref() {
            FeatureOperationError::ResourcesUnsupported => Some("resources"),
            FeatureOperationError::PromptsUnsupported => Some("prompts"),
            _ => None,
        },
        FeatureRunError::Completion(error) => match error.as_ref() {
            CompletionCallError::CompletionUnsupported => Some("argument completion"),
            CompletionCallError::ResourcesUnsupported => Some("resources"),
            CompletionCallError::PromptsUnsupported => Some("prompts"),
            _ => None,
        },
        _ => None,
    }
}

fn resource_images(contents: &[trogonai_harness_mcp::features::common::ResourceContent]) -> Vec<ToolImage> {
    let mut encoded_bytes = 0usize;
    contents
        .iter()
        .filter_map(|content| {
            let ResourceData::Blob(data) = &content.data else {
                return None;
            };
            let mime_type = content.mime_type.as_deref()?;
            let next_bytes = encoded_bytes.checked_add(data.len())?;
            if next_bytes > MAX_RESULT_FRAME_BYTES || !valid_image(data, mime_type) {
                return None;
            }
            encoded_bytes = next_bytes;
            Some(ToolImage {
                data: data.clone(),
                mime_type: mime_type.to_owned(),
            })
        })
        .take(MAX_TOOL_IMAGES)
        .collect()
}

fn prompt_images(messages: &[trogonai_harness_mcp::features::prompts::Message]) -> Vec<ToolImage> {
    let content = messages
        .iter()
        .filter_map(|message| serde_json::from_str::<Value>(&message.content_json).ok())
        .flat_map(|value| match value {
            Value::Array(items) => items,
            item => vec![item],
        })
        .collect::<Vec<_>>();
    extract_tool_images(&content)
}

/// The text a server's own refusal is shown to the model as, when that is what
/// the ask came back with.
fn refusal_or(error: FeatureOperationError) -> Result<String, FeatureRunError> {
    if let FeatureOperationError::Call(call) = &error
        && let FeatureCallError::Protocol(ProtocolError {
            code,
            message,
            data_json,
        }) = call.as_ref()
    {
        return Ok(protocol_diagnostic(*code, message, data_json.as_deref()));
    }
    Err(error.into())
}

/// How a catalog listing reaches the server.
fn query<'call, 'reader>(run: FeatureRun<'call, 'reader>) -> FeatureQuery<'call, 'reader> {
    FeatureQuery {
        connect: run.connect,
        reader: run.reader,
        catalog_limits: run.catalog_limits,
        discovering: run.runtime.discovering,
    }
}

/// How an ask about one entry reaches the server.
fn operation<'call, 'reader>(
    run: FeatureRun<'call, 'reader>,
    options: FeatureCallOptions<'call>,
) -> FeatureOperation<'call, 'reader> {
    FeatureOperation {
        connect: run.connect,
        reader: run.reader,
        catalog_limits: run.catalog_limits,
        responder: options.input_responder,
        elicitation_host: run.elicitation_host,
        retiring: run.retiring,
        runtime: run.runtime,
        catalog_invalidated: run.catalog_invalidated,
    }
}

/// How a completion ask reaches the server.
fn completion_call<'call, 'reader>(run: FeatureRun<'call, 'reader>) -> CompletionCall<'call, 'reader> {
    CompletionCall {
        connect: run.connect,
        reader: run.reader,
        catalog_limits: run.catalog_limits,
        limits: run.completion_limits,
        discovering: run.runtime.discovering,
        retiring: run.retiring,
        catalog_invalidated: run.catalog_invalidated,
    }
}

#[cfg(test)]
mod tests;
