use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use trogonai_harness_types::service_tier::{PremiumLatencyCapability, ServedServiceTier, ServiceTierPreference};

use async_trait::async_trait;
use futures_channel::{mpsc, oneshot};
use futures_util::future::{Either, select};
use futures_util::{FutureExt, SinkExt, Stream};

use crate::constants::EVENT_BACKLOG;
use trogonai_harness_contracts::provider::{
    AttemptOwner, Delivery, DynamicFunctionTool, EventStream, NetworkFailure, NetworkFailureCause, ProviderError,
    ProviderRequest, StreamEvent, StreamProvider, ToolChoice, VisionMode,
};
use trogonai_harness_contracts::{PermissionTarget, ToolRisk, ToolSpec};
use trogonai_harness_gateway::model_catalog::{
    CatalogEntry, CatalogFailure, CatalogRequest, CatalogSource, FailureCategory,
};
use trogonai_harness_types::{
    Billing, FinishReason, GatewayTimestamp, GenerationId, HttpStatus, Message, ModelId, Provenance,
    ProviderCompletion, ProviderFailureCause, ProviderResultFault, ProviderUsage, ReasoningEffort, Role, ToolCall,
    ToolCallId, ToolIdentityFault, ToolName, ToolOutputFragment, ToolStatus,
};
use wit_bindgen::rt::async_support::{StreamReader, StreamResult, spawn_local};

use crate::bindings::trogonstack::trogonai_provider::{host_provider, types as wit};

#[derive(Debug, Clone, Copy)]
pub struct HostStreamProvider;

#[async_trait]
impl StreamProvider for HostStreamProvider {
    async fn premium_latency_capability(
        &self,
        model: &ModelId,
        routing: &trogonai_harness_types::ProviderRouting,
    ) -> Result<trogonai_harness_types::service_tier::PremiumLatencyCapability, ProviderError> {
        let entries = host_provider::model_catalog().await.map_err(error_from_wit)?;
        Ok(premium_capability_from_catalog(&entries, model, routing))
    }

    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let request = request_to_wit(request)?;
        let reader = host_provider::stream_turn(request).await.map_err(error_from_wit)?;
        Ok(bridge_provider_stream(reader))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        host_provider::models()
            .await
            .map_err(error_from_wit)?
            .into_iter()
            .map(|model| {
                ModelId::new(model).map_err(|_| ProviderError::Malformed("host returned an invalid model".into()))
            })
            .collect()
    }
}

fn bridge_provider_stream(mut reader: StreamReader<Result<wit::StreamEvent, wit::ProviderError>>) -> EventStream {
    let (mut sender, receiver) = mpsc::channel(EVENT_BACKLOG);
    let (cancel_sender, cancel_receiver) = oneshot::channel();
    spawn_local(async move {
        let mut cancel_receiver = Box::pin(cancel_receiver.fuse());
        loop {
            let read = Box::pin(reader.read(Vec::with_capacity(8)).fuse());
            let (status, items) = match select(read, cancel_receiver).await {
                Either::Left((result, remaining_cancel)) => {
                    cancel_receiver = remaining_cancel;
                    result
                }
                Either::Right(_) => return,
            };
            for item in items {
                let converted = item.map_err(error_from_wit).and_then(event_from_wit);
                if sender.send(converted).await.is_err() {
                    return;
                }
            }
            if !matches!(status, StreamResult::Complete(_)) {
                return;
            }
        }
    });
    Box::pin(BridgedEventStream {
        receiver,
        cancel: Some(cancel_sender),
    })
}

fn premium_capability_from_catalog(
    entries: &[wit::ModelCapabilities],
    model: &ModelId,
    routing: &trogonai_harness_types::ProviderRouting,
) -> trogonai_harness_types::service_tier::PremiumLatencyCapability {
    if trogonai_harness_gateway::premium_latency::admit(
        ServiceTierPreference::Ultrafast,
        trogonai_harness_types::ProviderId::Gateway,
        model.as_str(),
        PremiumLatencyCapability::Ultrafast,
        routing,
    )
    .is_err()
    {
        return PremiumLatencyCapability::Unsupported;
    }
    entries
        .iter()
        .find(|entry| entry.model == model.as_str())
        .map_or(PremiumLatencyCapability::Unknown, |entry| match entry.premium_latency {
            wit::PremiumLatencyCapability::Unknown => PremiumLatencyCapability::Unknown,
            wit::PremiumLatencyCapability::Unsupported => PremiumLatencyCapability::Unsupported,
            wit::PremiumLatencyCapability::Ultrafast => PremiumLatencyCapability::Ultrafast,
        })
}

struct BridgedEventStream {
    receiver: mpsc::Receiver<Result<StreamEvent, ProviderError>>,
    cancel: Option<oneshot::Sender<()>>,
}

impl Stream for BridgedEventStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.receiver).poll_next(context)
    }
}

impl Drop for BridgedEventStream {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

#[cfg(not(feature = "durable-bound-worker"))]
pub fn provider() -> Arc<dyn StreamProvider> {
    Arc::new(HostStreamProvider)
}

#[cfg(any(test, feature = "durable-bound-worker"))]
#[derive(Clone)]
pub(crate) enum BoundRequestProfile {
    Agent,
    ManagedUserText(Arc<std::sync::OnceLock<(usize, trogonai_harness_types::ContentHash)>>),
}

#[cfg(any(test, feature = "durable-bound-worker"))]
impl BoundRequestProfile {
    pub(crate) fn parse(configuration: Option<&[u8]>) -> Result<Self, ProviderError> {
        let invalid = || ProviderError::BadRequest("invalid bound request profile".into());
        let Some(bytes) = configuration else {
            return Ok(Self::Agent);
        };
        let config: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        match config.get("providerRequestProfile") {
            None => Ok(Self::Agent),
            Some(serde_json::Value::String(value)) if value == "managed-user-text-v1" => {
                Ok(Self::ManagedUserText(Arc::default()))
            }
            Some(_) => Err(invalid()),
        }
    }

    // Capture the submitted byte boundary before context notes are rendered.
    // Keep only a fingerprint, scoped to this one managed operation.
    pub(crate) fn admit_prompt(&self, text: &str, has_images: bool) -> Result<(), ProviderError> {
        let Self::ManagedUserText(pin) = self else {
            return Ok(());
        };
        if text.is_empty()
            || has_images
            || pin
                .set((text.len(), trogonai_harness_types::ContentHash::of(text.as_bytes())))
                .is_err()
        {
            return Err(ProviderError::BadRequest(
                "expected a single managed text prompt".into(),
            ));
        }
        Ok(())
    }

    // The agent adds a local instruction prefix, tool catalog and model defaults.
    // Only the original user text belongs to the approved Session operation.
    fn project(&self, mut request: ProviderRequest) -> Result<ProviderRequest, ProviderError> {
        let Self::ManagedUserText(pin) = self else {
            return Ok(request);
        };
        let invalid = || ProviderError::BadRequest("managed turns require one user text message".into());
        let Some(Message::User { mut content, images }) = request.messages.pop() else {
            return Err(invalid());
        };
        let (len, hash) = pin.get().ok_or_else(invalid)?;
        let (original, suffix) = content.split_at_checked(*len).ok_or_else(invalid)?;
        if trogonai_harness_types::ContentHash::of(original.as_bytes()) != *hash
            || !(suffix.is_empty() || suffix.starts_with("\n\n"))
            || !images.is_empty()
            || !request
                .messages
                .iter()
                .all(|entry| matches!(entry, Message::System { .. }))
            || !request.images.is_empty()
            || !request.selected_dynamic.is_empty()
            || !matches!(request.tool_choice, ToolChoice::Auto | ToolChoice::None)
            || request.options.response_format.is_some()
            || request.options.vision == VisionMode::Required
        {
            return Err(invalid());
        }
        content.truncate(*len);
        Ok(ProviderRequest {
            model: request.model,
            messages: vec![Message::user(content)],
            tools: Vec::new(),
            selected_dynamic: Vec::new(),
            tool_choice: ToolChoice::None,
            options: trogonai_harness_contracts::provider::RequestOptions {
                deadline: request.options.deadline,
                retries: request.options.retries,
                ..Default::default()
            },
            images: request.images,
        })
    }
}

#[cfg(feature = "durable-bound-worker")]
struct BoundHostStreamProvider {
    profile: BoundRequestProfile,
    admitted: trogonai_harness_contracts::provider::HostProviderBinding,
}

#[cfg(feature = "durable-bound-worker")]
#[async_trait]
impl StreamProvider for BoundHostStreamProvider {
    fn host_binding(&self) -> Option<trogonai_harness_contracts::provider::HostProviderBinding> {
        Some(self.admitted)
    }

    async fn premium_latency_capability(
        &self,
        model: &ModelId,
        routing: &trogonai_harness_types::ProviderRouting,
    ) -> Result<trogonai_harness_types::service_tier::PremiumLatencyCapability, ProviderError> {
        HostStreamProvider.premium_latency_capability(model, routing).await
    }

    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let request = request_to_wit(self.profile.project(request)?)?;
        let reader = crate::bindings::trogonstack::trogonai_provider::host_provider_binding::stream_bound(
            encode_binding(self.admitted),
            request,
        )
        .await
        .map_err(error_from_wit)?;
        Ok(bridge_provider_stream(reader))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        HostStreamProvider.models().await
    }
}

#[cfg(feature = "durable-bound-worker")]
pub(crate) async fn required_bound_provider(
    profile: BoundRequestProfile,
) -> Result<Arc<dyn StreamProvider>, ProviderError> {
    let fixed = crate::bindings::trogonstack::trogonai_provider::host_provider_binding::current_binding()
        .await
        .map_err(error_from_wit)?
        .ok_or_else(|| ProviderError::Unauthorized("durable host-provider binding is unavailable".to_owned()))?;
    Ok(Arc::new(BoundHostStreamProvider {
        profile,
        admitted: decode_binding(fixed),
    }))
}

#[cfg(feature = "durable-bound-worker")]
fn encode_binding(binding: trogonai_harness_contracts::provider::HostProviderBinding) -> (u64, u64, u64, u64) {
    let digest = binding.digest();
    let chunks = digest.as_bytes().as_chunks::<8>().0;
    (
        u64::from_le_bytes(chunks[0]),
        u64::from_le_bytes(chunks[1]),
        u64::from_le_bytes(chunks[2]),
        u64::from_le_bytes(chunks[3]),
    )
}

#[cfg(feature = "durable-bound-worker")]
fn decode_binding(fixed: (u64, u64, u64, u64)) -> trogonai_harness_contracts::provider::HostProviderBinding {
    let mut bytes = [0_u8; 32];
    for (target, word) in bytes
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip([fixed.0, fixed.1, fixed.2, fixed.3])
    {
        target.copy_from_slice(&word.to_le_bytes());
    }
    trogonai_harness_contracts::provider::HostProviderBinding::new(trogonai_harness_types::ContentHash::from_bytes(
        bytes,
    ))
}

#[derive(Debug, Clone, Copy)]
pub struct HostModelCatalog;

#[async_trait]
impl CatalogSource for HostModelCatalog {
    async fn fetch(&self, _request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailure> {
        let described = host_provider::model_catalog()
            .await
            .map_err(|error| catalog_failure(&error))?;
        Ok(described.into_iter().filter_map(catalog_entry_from_wit).collect())
    }
}

pub(crate) async fn declared_catalog() -> Result<Vec<CatalogEntry>, wit::ProviderError> {
    Ok(host_provider::model_catalog()
        .await?
        .into_iter()
        .filter_map(catalog_entry_from_wit)
        .collect())
}

pub fn model_catalog() -> Arc<dyn CatalogSource> {
    Arc::new(HostModelCatalog)
}

/// Whether the embedding host declares `model` capable of provider-executed
/// web search.
///
/// Reads the host's own catalog signal rather than a network gateway fetch,
/// since the embedding host is the one that knows what its provider backend
/// can do for a given model.
pub(crate) async fn supports_web_search(model: &ModelId) -> bool {
    let Ok(entries) = host_provider::model_catalog().await else {
        return false;
    };
    web_search_supported_by(&entries, model)
}

fn web_search_supported_by(entries: &[wit::ModelCapabilities], model: &ModelId) -> bool {
    entries
        .iter()
        .any(|entry| entry.model == model.as_str() && entry.web_search)
}

fn catalog_entry_from_wit(value: wit::ModelCapabilities) -> Option<CatalogEntry> {
    Some(CatalogEntry {
        name: None,
        id: ModelId::new(value.model).ok()?,
        model_type: "language".to_owned(),
        released: 0,
        has_tool_use: value.tool_use,
        has_reasoning: value.reasoning,
        reasoning_efforts: value
            .reasoning_efforts
            .iter()
            .filter_map(|effort| effort.parse::<ReasoningEffort>().ok())
            .collect(),
        supports_fast_mode: value.fast_mode,
        premium_latency: match value.premium_latency {
            wit::PremiumLatencyCapability::Unknown => {
                trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown
            }
            wit::PremiumLatencyCapability::Unsupported => {
                trogonai_harness_types::service_tier::PremiumLatencyCapability::Unsupported
            }
            wit::PremiumLatencyCapability::Ultrafast => {
                trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast
            }
        },
        has_vision: value.vision,
        has_file_input: value.file_input,
        has_web_search: value.web_search,
        has_explicit_caching: value.explicit_caching,
        has_implicit_caching: value.implicit_caching,
        context_window: value.context_window,
        max_tokens: value.max_output_tokens,
        web_search_price: None,
    })
}

fn catalog_failure(error: &wit::ProviderError) -> CatalogFailure {
    match error {
        wit::ProviderError::Cancelled => CatalogFailure::new(FailureCategory::Cancellation),
        wit::ProviderError::Unauthorized(_) => CatalogFailure::new(FailureCategory::Authentication),
        wit::ProviderError::RateLimited(_) => CatalogFailure {
            category: FailureCategory::RateLimited,
            http_status: None,
            retryable: true,
        },
        wit::ProviderError::Upstream(upstream) => CatalogFailure {
            category: FailureCategory::HttpStatus,
            http_status: Some(HttpStatus::new(upstream.status)),
            retryable: false,
        },
        wit::ProviderError::Transport(_) => CatalogFailure::new(FailureCategory::Transport),
        wit::ProviderError::BadRequest(_) | wit::ProviderError::Malformed(_) => {
            CatalogFailure::new(FailureCategory::MalformedResponse)
        }
    }
}

fn request_to_wit(request: ProviderRequest) -> Result<wit::TurnRequest, ProviderError> {
    let mut instructions = Vec::new();
    let mut messages = Vec::new();
    let mut image_positions = std::collections::BTreeMap::new();
    for (index, message) in request.messages.into_iter().enumerate() {
        if message.role() == Role::System {
            instructions.push(message_to_wit(message)?);
        } else {
            if message.role() == Role::User {
                image_positions.insert(index, messages.len());
            }
            messages.push(message_to_wit(message)?);
        }
    }
    Ok(wit::TurnRequest {
        model: request.model.as_str().to_owned(),
        instructions,
        messages,
        tools: wit::ToolSelection {
            advertised: request
                .tools
                .into_iter()
                .map(tool_spec_to_wit)
                .collect::<Result<_, _>>()?,
            additional: Vec::new(),
            selected_dynamic: request
                .selected_dynamic
                .into_iter()
                .map(dynamic_tool_to_wit)
                .collect::<Result<_, _>>()?,
        },
        tool_choice: match request.tool_choice {
            ToolChoice::Auto => wit::ToolChoice::Auto,
            ToolChoice::None => wit::ToolChoice::None,
            ToolChoice::Required => wit::ToolChoice::Required,
            ToolChoice::Named(name) => wit::ToolChoice::Named(name.as_str().to_owned()),
        },
        options: wit::RequestOptions {
            max_output_tokens: request.options.max_output_tokens,
            vision: match request.options.vision {
                VisionMode::Unavailable => wit::VisionMode::Unavailable,
                VisionMode::Optional => wit::VisionMode::Optional,
                VisionMode::Required => wit::VisionMode::Required,
            },
            response_format: request
                .options
                .response_format
                .map(|format| wit::StructuredResponseFormat {
                    name: format.name,
                    description: format.description,
                    schema_json: format.schema.to_string(),
                }),
            deadline_millis: request
                .options
                .deadline
                .map(|value| u64::try_from(value.as_millis()))
                .transpose()
                .map_err(|_| ProviderError::BadRequest("provider deadline is too large".into()))?,
            retries: match request.options.retries {
                AttemptOwner::Transport => wit::AttemptOwner::Transport,
                AttemptOwner::Agent => wit::AttemptOwner::Agent,
            },
            provider: wit::ProviderOptions {
                reasoning: request.options.provider.reasoning.map(|value| value.to_string()),
                fast: request.options.provider.fast,
                service_tier: match request.options.provider.service_tier {
                    trogonai_harness_types::service_tier::ServiceTierPreference::Off => wit::ServiceTierPreference::Off,
                    trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast => {
                        wit::ServiceTierPreference::Ultrafast
                    }
                },
                parallel_tool_calls: request.options.provider.parallel_tool_calls,
                prompt_caching: request.options.provider.prompt_caching,
                provider_order: request
                    .options
                    .provider
                    .routing
                    .order()
                    .slugs()
                    .iter()
                    .map(|slug| slug.as_str().to_owned())
                    .collect(),
                provider_strict: request.options.provider.routing.strict(),
            },
        },
        images: request
            .images
            .message_indexes()
            .map(|index| {
                Ok(wit::MessageImages {
                    message_index: u32::try_from(
                        *image_positions.get(&index).ok_or_else(|| {
                            ProviderError::BadRequest("provider images require a user message".into())
                        })?,
                    )
                    .map_err(|_| ProviderError::BadRequest("provider message index is too large".into()))?,
                    images: request
                        .images
                        .for_message(index)
                        .iter()
                        .map(|image| wit::Image {
                            media_type: image.media_type().to_owned(),
                            data: image.bytes().to_vec(),
                        })
                        .collect(),
                })
            })
            .collect::<Result<_, ProviderError>>()?,
    })
}

fn tool_spec_to_wit(spec: ToolSpec) -> Result<wit::ToolSpec, ProviderError> {
    Ok(wit::ToolSpec {
        name: spec.name.as_str().to_owned(),
        description: spec.description,
        input_schema_json: serde_json::to_string(&spec.input_schema)
            .map_err(|_| ProviderError::BadRequest("tool schema is invalid".into()))?,
        risk: match spec.risk {
            ToolRisk::ReadOnly => wit::Risk::ReadOnly,
            ToolRisk::Reversible => wit::Risk::Reversible,
            ToolRisk::Irreversible => wit::Risk::Irreversible,
        },
        permission_target: match spec.permission_target {
            PermissionTarget::ToolName => wit::PermissionTarget::ToolName,
            PermissionTarget::PathExisting => wit::PermissionTarget::PathExisting,
            PermissionTarget::PathOptionalExisting => wit::PermissionTarget::PathOptionalExisting,
            PermissionTarget::PathCreateParent => wit::PermissionTarget::PathCreateParent,
            PermissionTarget::PathExistingParent => wit::PermissionTarget::PathExistingParent,
            PermissionTarget::CommandCwd => wit::PermissionTarget::CommandCwd,
            PermissionTarget::Url => wit::PermissionTarget::Url,
        },
    })
}

fn dynamic_tool_to_wit(tool: DynamicFunctionTool) -> Result<wit::DynamicFunctionTool, ProviderError> {
    Ok(wit::DynamicFunctionTool {
        name: tool.name.as_str().to_owned(),
        description: tool.description,
        input_schema_json: serde_json::to_string(&tool.input_schema)
            .map_err(|_| ProviderError::BadRequest("dynamic tool schema is invalid".into()))?,
        mcp_binding: tool.mcp_binding.map(|binding| wit::McpToolBinding {
            runtime_generation: binding.runtime_generation,
            connection_generation: binding.connection_generation,
            catalog_generation: binding.catalog_generation,
            auth_generation: binding.auth_generation,
            authority_id: binding.authority_id,
            definition_digest: binding.definition_digest.as_bytes().to_vec(),
        }),
    })
}

fn message_to_wit(message: Message) -> Result<wit::Message, ProviderError> {
    Ok(match message {
        Message::ExternalObservation { .. } | Message::ContextNote { .. } | Message::ContextSnapshot { .. } => {
            return Err(ProviderError::Malformed("unprojected context metadata".into()));
        }
        Message::System { content } => wit::Message::System(content),
        Message::User { content, images } => wit::Message::User(wit::UserMessage {
            content,
            images: images
                .into_iter()
                .map(|image| {
                    Ok(wit::ImageAttachment {
                        id: u32::try_from(image.id)
                            .map_err(|_| ProviderError::BadRequest("image id is too large".into()))?,
                        path: image.path,
                        media_type: image.media_type,
                        snapshot_path: image.snapshot_path,
                        snapshot_sha256: image.snapshot_sha256,
                    })
                })
                .collect::<Result<_, ProviderError>>()?,
        }),
        Message::PermissionFeedback { content, tool_call_id } => {
            wit::Message::PermissionFeedback(wit::PermissionFeedback {
                content,
                tool_call_id: tool_call_id.map(|id| id.as_str().to_owned()),
            })
        }
        Message::Assistant {
            content,
            tool_calls,
            provider_replay,
            standalone_response,
        } => wit::Message::Assistant(wit::AssistantMessage {
            content,
            tool_calls: tool_calls.into_iter().map(tool_call_to_wit).collect::<Result<_, _>>()?,
            provider_replay: provider_replay.map(|replay| wit::ProviderReplay {
                provider: replay.source.provider.label().to_owned(),
                model: replay.source.model.as_str().to_owned(),
                parts_json: replay.parts_json,
            }),
            standalone_response,
        }),
        Message::ToolResult {
            tool_call_id,
            tool_name,
            content,
            status,
            memory,
            ..
        } => wit::Message::ToolResult(wit::ToolResultMessage {
            tool_call_id: tool_call_id.as_str().to_owned(),
            tool_name: tool_name.as_str().to_owned(),
            content,
            status: match status {
                ToolStatus::Success => wit::ToolStatus::Success,
                ToolStatus::Error => wit::ToolStatus::Error,
                ToolStatus::Cancelled => wit::ToolStatus::Cancelled,
                ToolStatus::Denied => wit::ToolStatus::Denied,
            },
            images: memory
                .as_ref()
                .map(|memory| {
                    memory
                        .images()
                        .iter()
                        .map(|image| wit::ToolOutputImage {
                            data_base64: image.data.clone(),
                            media_type: image.mime_type.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            output_fragments: memory
                .as_ref()
                .map(|memory| {
                    memory
                        .output_fragments()
                        .iter()
                        .map(|fragment| match fragment {
                            ToolOutputFragment::Json(value) => wit::ToolOutputFragment::Json(value.value().to_string()),
                            ToolOutputFragment::LinkedResource(resource) => {
                                wit::ToolOutputFragment::LinkedResource(wit::LinkedResource {
                                    uri: resource.uri().to_owned(),
                                    media_type: resource.media_type().map(str::to_owned),
                                    text: resource.text().map(str::to_owned),
                                })
                            }
                        })
                        .collect()
                })
                .unwrap_or_default(),
        }),
    })
}

fn tool_call_to_wit(call: ToolCall) -> Result<wit::ToolCall, ProviderError> {
    if !call.arguments_are_wellformed() {
        return Err(ProviderError::BadRequest("tool arguments are invalid".into()));
    }
    Ok(wit::ToolCall {
        id: call.id.as_str().to_owned(),
        name: call.name.as_str().to_owned(),
        arguments_json: call.arguments_json,
        provenance: match call.provenance {
            Provenance::Local => wit::ToolProvenance::Local,
            Provenance::ProviderExecuted { result } => wit::ToolProvenance::ProviderExecuted(result),
        },
        provisional_id: call.provisional_id.map(|id| id.as_str().to_owned()),
    })
}

fn event_from_wit(event: wit::StreamEvent) -> Result<StreamEvent, ProviderError> {
    Ok(match event {
        wit::StreamEvent::Content(value) => StreamEvent::Content(value),
        wit::StreamEvent::Reasoning(value) => StreamEvent::Reasoning(value),
        wit::StreamEvent::ToolCallStarted(value) => StreamEvent::ToolCallStarted {
            id: ToolCallId::new(value.id).map_err(|_| ProviderError::Malformed("invalid tool call id".into()))?,
            name: ToolName::new(value.name).map_err(|_| ProviderError::Malformed("invalid tool name".into()))?,
        },
        wit::StreamEvent::ToolArguments(value) => StreamEvent::ToolArguments {
            id: ToolCallId::new(value.id).map_err(|_| ProviderError::Malformed("invalid tool call id".into()))?,
            chunk: value.chunk,
        },
        wit::StreamEvent::Finished(value) => StreamEvent::Finished(Box::new(completion_from_wit(value)?)),
    })
}

fn completion_from_wit(value: wit::TurnOutcome) -> Result<ProviderCompletion, ProviderError> {
    Ok(ProviderCompletion {
        content: value.content,
        tool_calls: value
            .tool_calls
            .into_iter()
            .map(tool_call_from_wit)
            .collect::<Result<_, _>>()?,
        generation_id: value
            .generation_id
            .map(|id| GenerationId::parse(&id))
            .transpose()
            .map_err(|_| ProviderError::Malformed("invalid generation id".into()))?,
        served_service_tier: value.served_service_tier.map(served_tier_from_wit),
        served_provider: value
            .served_provider
            .and_then(|name| trogonai_harness_types::ServedProvider::parse(&name).ok()),
        usage: ProviderUsage {
            input_tokens: value.usage.input_tokens,
            output_tokens: value.usage.output_tokens,
            cache_read_tokens: value.usage.cache_read_tokens,
            cache_write_tokens: value.usage.cache_write_tokens,
            reasoning_tokens: value.usage.reasoning_tokens,
            charged_micros: None,
        },
        billing: value.billing.map(billing_from_wit).transpose()?,
        generation_metadata_invalid: value.generation_metadata_invalid,
        delivery_ambiguous: value.delivery_ambiguous,
        provider_result_fault: value.provider_result_fault.map(fault_from_wit),
        provider_failure_cause: value.provider_failure_cause.map(|cause| match cause {
            wit::ProviderFailureCause::GatewayStreamTimeout => ProviderFailureCause::GatewayStreamTimeout,
            wit::ProviderFailureCause::NonRetryable => ProviderFailureCause::NonRetryable,
            wit::ProviderFailureCause::RateLimited => ProviderFailureCause::RateLimited,
            wit::ProviderFailureCause::MalformedAnswer => ProviderFailureCause::MalformedAnswer,
            wit::ProviderFailureCause::QuotaExhausted => ProviderFailureCause::QuotaExhausted,
        }),
        provider_failure_detail: value.provider_failure_detail,
        provider_state_json: value.provider_state_json,
        finish_reason: value.finish_reason.map(|reason| match reason {
            wit::FinishReason::Stop => FinishReason::Stop,
            wit::FinishReason::ToolCalls => FinishReason::ToolCalls,
            wit::FinishReason::Length => FinishReason::Length,
            wit::FinishReason::ContentFilter => FinishReason::ContentFilter,
            wit::FinishReason::ProviderError => FinishReason::ProviderError,
            wit::FinishReason::Other => FinishReason::Other,
        }),
    })
}

fn tool_call_from_wit(value: wit::ToolCall) -> Result<ToolCall, ProviderError> {
    let id = ToolCallId::new(value.id).map_err(|_| ProviderError::Malformed("invalid tool call id".into()))?;
    let name = ToolName::new(value.name).map_err(|_| ProviderError::Malformed("invalid tool name".into()))?;
    let provisional_id = value
        .provisional_id
        .map(ToolCallId::new)
        .transpose()
        .map_err(|_| ProviderError::Malformed("invalid provisional tool call id".into()))?;
    let mut call = match value.provenance {
        wit::ToolProvenance::Local => ToolCall::local(id, name, value.arguments_json),
        wit::ToolProvenance::ProviderExecuted(result) => {
            ToolCall::provider_executed(id, name, value.arguments_json, result)
        }
    };
    call.provisional_id = provisional_id;
    if !call.arguments_are_wellformed() {
        return Err(ProviderError::Malformed("invalid tool arguments".into()));
    }
    Ok(call)
}

fn billing_from_wit(value: wit::Billing) -> Result<Billing, ProviderError> {
    if !value.total_cost.is_finite() || value.total_cost < 0.0 {
        return Err(ProviderError::Malformed("invalid billing cost".into()));
    }
    Ok(Billing {
        created_at: GatewayTimestamp::from_millis(value.created_at_millis),
        model: ModelId::new(value.model).map_err(|_| ProviderError::Malformed("invalid billing model".into()))?,
        total_cost: value.total_cost,
        input_tokens: value.input_tokens,
        output_tokens: value.output_tokens,
        cache_read_tokens: value.cache_read_tokens,
        cache_write_tokens: value.cache_write_tokens,
        reasoning_tokens: value.reasoning_tokens,
        billable_web_search_calls: value.billable_web_search_calls,
    })
}

fn fault_from_wit(value: wit::ProviderResultFault) -> ProviderResultFault {
    match value {
        wit::ProviderResultFault::IdentityAbsent => ProviderResultFault::Identity(ToolIdentityFault::Absent),
        wit::ProviderResultFault::IdentityEmpty => ProviderResultFault::Identity(ToolIdentityFault::Empty),
        wit::ProviderResultFault::IdentityWrongType => ProviderResultFault::Identity(ToolIdentityFault::WrongType),
        wit::ProviderResultFault::Unmatched => ProviderResultFault::Unmatched,
        wit::ProviderResultFault::Ambiguous => ProviderResultFault::Ambiguous,
        wit::ProviderResultFault::MissingResult => ProviderResultFault::MissingResult,
        wit::ProviderResultFault::IncompleteStreamedInput => ProviderResultFault::IncompleteStreamedInput,
        wit::ProviderResultFault::InvalidToolInput => ProviderResultFault::InvalidToolInput,
        wit::ProviderResultFault::ConflictingToolName => ProviderResultFault::ConflictingToolName,
        wit::ProviderResultFault::MalformedProviderExecuted => ProviderResultFault::MalformedProviderExecuted,
        wit::ProviderResultFault::ProvenanceContradiction => ProviderResultFault::ProvenanceContradiction,
        wit::ProviderResultFault::MalformedPreliminary => ProviderResultFault::MalformedPreliminary,
        wit::ProviderResultFault::DuplicateResult => ProviderResultFault::DuplicateResult,
    }
}

fn error_from_wit(value: wit::ProviderError) -> ProviderError {
    match value {
        wit::ProviderError::Unauthorized(value) => ProviderError::Unauthorized(value),
        wit::ProviderError::RateLimited(value) => ProviderError::RateLimited {
            retry_after: value.retry_after_millis.map(Duration::from_millis),
        },
        wit::ProviderError::BadRequest(value) => ProviderError::BadRequest(value),
        wit::ProviderError::Upstream(value) => ProviderError::from_upstream(value.status, value.message),
        wit::ProviderError::Transport(value) => ProviderError::Transport {
            message: value.message,
            failure: NetworkFailure {
                cause: match value.failure.cause {
                    wit::NetworkFailureCause::TransportInterrupted => NetworkFailureCause::TransportInterrupted,
                    wit::NetworkFailureCause::SystemResumed => NetworkFailureCause::SystemResumed,
                    wit::NetworkFailureCause::ConnectivityLost => NetworkFailureCause::ConnectivityLost,
                    wit::NetworkFailureCause::StreamStalled => NetworkFailureCause::StreamStalled,
                },
                delivery: match value.failure.delivery {
                    wit::Delivery::DefinitelyUnsent => Delivery::DefinitelyUnsent,
                    wit::Delivery::PossiblySent => Delivery::PossiblySent,
                },
            },
        },
        wit::ProviderError::Malformed(value) => ProviderError::from_wit_malformed(value),
        wit::ProviderError::Cancelled => ProviderError::Cancelled,
    }
}

fn served_tier_from_wit(tier: wit::ServedServiceTier) -> trogonai_harness_types::service_tier::ServedServiceTier {
    match tier {
        wit::ServedServiceTier::Standard => ServedServiceTier::Standard,
        wit::ServedServiceTier::Flex => ServedServiceTier::Flex,
        wit::ServedServiceTier::Priority => ServedServiceTier::Priority,
        wit::ServedServiceTier::Ultrafast => ServedServiceTier::Ultrafast,
    }
}

#[cfg(test)]
mod tests;
