//! Typed conversions for the contract-only provider component role.

use std::collections::BTreeSet;
use std::time::Duration;

use trogonai_harness_contracts::provider::{
    AttemptOwner, Delivery, DynamicFunctionTool, NetworkFailure, NetworkFailureCause, ProviderError, ProviderOptions,
    RequestData, RequestOptions, StreamEvent, StructuredResponseFormat, ToolChoice, ToolSelection, VerifiedImages,
    VisionMode,
};
use trogonai_harness_contracts::tool::{PermissionTarget, ToolRisk, ToolSpec};
use trogonai_harness_gateway::model_catalog::CatalogEntry;
use trogonai_harness_types::{
    Billing, ContentHash, EffortName, FinishReason, GatewayTimestamp, GenerationId, ImageAttachment, McpToolBinding,
    Message, ModelId, Provenance, ProviderCompletion, ProviderFailureCause, ProviderId, ProviderReplay,
    ProviderResultFault, ProviderSelection, ProviderUsage, ToolCall, ToolCallId, ToolIdentityFault, ToolImage,
    ToolLinkedResource, ToolName, ToolOutputFragment, ToolResultMemory, ToolStatus, ToolStructuredContent,
};

use crate::provider_component::trogonstack::trogonai_provider::types as wit;
use trogonai_harness_types::service_tier::ServedServiceTier as Tier;

/// A native value could not be represented faithfully by the provider ABI.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderConversionError {
    /// Trusted instructions and conversation messages occupied the wrong lanes.
    #[error("provider prompt lanes are invalid")]
    InvalidPrompt,
    /// A WIT string did not satisfy the native value object's rules.
    #[error("provider field `{0}` is invalid")]
    InvalidValue(&'static str),
    /// An opaque JSON field was malformed or had the wrong root shape.
    #[error("provider JSON field `{0}` is invalid")]
    InvalidJson(&'static str),
    /// A host-sized index could not fit the WIT integer width.
    #[error("provider field `{0}` exceeds the component integer range")]
    OutOfRange(&'static str),
}

/// Converts one native request into the generated WIT binding type.
///
/// The provider role remains contract-only. This function performs the same
/// validation a future adapter must complete before it calls admission.
pub fn request_to_wit(request: &RequestData) -> Result<wit::TurnRequest, ProviderConversionError> {
    request
        .validate_prompt()
        .map_err(|_| ProviderConversionError::InvalidPrompt)?;

    Ok(wit::TurnRequest {
        model: request.model.as_str().to_owned(),
        instructions: request
            .instructions
            .iter()
            .map(message_to_wit)
            .collect::<Result<_, _>>()?,
        messages: request.messages.iter().map(message_to_wit).collect::<Result<_, _>>()?,
        tools: wit::ToolSelection {
            advertised: request
                .tools
                .advertised
                .iter()
                .map(tool_spec_to_wit)
                .collect::<Result<_, _>>()?,
            additional: request
                .tools
                .additional
                .iter()
                .map(tool_spec_to_wit)
                .collect::<Result<_, _>>()?,
            selected_dynamic: request
                .tools
                .selected_dynamic
                .iter()
                .map(dynamic_tool_to_wit)
                .collect::<Result<_, _>>()?,
        },
        tool_choice: match &request.tool_choice {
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
                .as_ref()
                .map(|format| wit::StructuredResponseFormat {
                    name: format.name.clone(),
                    description: format.description.clone(),
                    schema_json: format.schema.to_string(),
                }),
            deadline_millis: request
                .options
                .deadline
                .map(|deadline| duration_millis(deadline, "deadline-millis"))
                .transpose()?,
            retries: match request.options.retries {
                AttemptOwner::Transport => wit::AttemptOwner::Transport,
                AttemptOwner::Agent => wit::AttemptOwner::Agent,
            },
            provider: wit::ProviderOptions {
                reasoning: request.options.provider.reasoning.as_ref().map(ToString::to_string),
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
                    message_index: u32::try_from(index)
                        .map_err(|_| ProviderConversionError::OutOfRange("message-index"))?,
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
            .collect::<Result<_, _>>()?,
    })
}

/// Converts an untrusted component request into validated native provider values.
pub fn request_from_wit(request: wit::TurnRequest) -> Result<RequestData, ProviderConversionError> {
    let mut images = VerifiedImages::none();
    let mut image_indexes = BTreeSet::new();
    for group in request.images {
        let index =
            usize::try_from(group.message_index).map_err(|_| ProviderConversionError::OutOfRange("message-index"))?;
        if !matches!(request.messages.get(index), Some(wit::Message::User(_))) || !image_indexes.insert(index) {
            return Err(ProviderConversionError::InvalidValue("message-index"));
        }
        let snapshots = group
            .images
            .into_iter()
            .map(|image| {
                let attachment = ImageAttachment {
                    id: 0,
                    path: "component-image".to_owned(),
                    media_type: image.media_type,
                    snapshot_path: Some("component-image".to_owned()),
                    snapshot_sha256: Some(ContentHash::of(&image.data).to_string()),
                };
                trogonai_harness_images::VerifiedSnapshot::verify(&attachment, image.data)
                    .map_err(|_| ProviderConversionError::InvalidValue("image"))
            })
            .collect::<Result<_, _>>()?;
        images.attach(index, snapshots);
    }

    let value = RequestData {
        model: ModelId::new(request.model).map_err(|_| ProviderConversionError::InvalidValue("model"))?,
        instructions: request
            .instructions
            .into_iter()
            .map(message_from_wit)
            .collect::<Result<_, _>>()?,
        messages: request
            .messages
            .into_iter()
            .map(message_from_wit)
            .collect::<Result<_, _>>()?,
        tools: ToolSelection {
            advertised: request
                .tools
                .advertised
                .into_iter()
                .map(tool_spec_from_wit)
                .collect::<Result<_, _>>()?,
            additional: request
                .tools
                .additional
                .into_iter()
                .map(tool_spec_from_wit)
                .collect::<Result<_, _>>()?,
            selected_dynamic: request
                .tools
                .selected_dynamic
                .into_iter()
                .map(dynamic_tool_from_wit)
                .collect::<Result<_, _>>()?,
        },
        tool_choice: tool_choice_from_wit(request.tool_choice)?,
        options: request_options_from_wit(request.options)?,
        images,
    };
    value
        .validate_prompt()
        .map_err(|_| ProviderConversionError::InvalidPrompt)?;
    Ok(value)
}

fn tool_choice_from_wit(value: wit::ToolChoice) -> Result<ToolChoice, ProviderConversionError> {
    match value {
        wit::ToolChoice::Auto => Ok(ToolChoice::Auto),
        wit::ToolChoice::None => Ok(ToolChoice::None),
        wit::ToolChoice::Required => Ok(ToolChoice::Required),
        wit::ToolChoice::Named(name) => ToolName::new(name)
            .map(ToolChoice::Named)
            .map_err(|_| ProviderConversionError::InvalidValue("tool-choice-name")),
    }
}

fn request_options_from_wit(value: wit::RequestOptions) -> Result<RequestOptions, ProviderConversionError> {
    Ok(RequestOptions {
        max_output_tokens: value.max_output_tokens,
        vision: match value.vision {
            wit::VisionMode::Unavailable => VisionMode::Unavailable,
            wit::VisionMode::Optional => VisionMode::Optional,
            wit::VisionMode::Required => VisionMode::Required,
        },
        response_format: value
            .response_format
            .map(|format| {
                Ok(StructuredResponseFormat {
                    name: format.name,
                    description: format.description,
                    schema: serde_json::from_str(&format.schema_json)
                        .map_err(|_| ProviderConversionError::InvalidJson("response-schema"))?,
                })
            })
            .transpose()?,
        deadline: value.deadline_millis.map(Duration::from_millis),
        retries: match value.retries {
            wit::AttemptOwner::Transport => AttemptOwner::Transport,
            wit::AttemptOwner::Agent => AttemptOwner::Agent,
        },
        provider: ProviderOptions {
            responses: Default::default(),
            prompt_cache_key: None,
            tool_errors: Default::default(),
            imported_calls: Vec::new(),
            statuses: Default::default(),
            reasoning: value
                .provider
                .reasoning
                .as_deref()
                .map(EffortName::new)
                .transpose()
                .map_err(|_| ProviderConversionError::InvalidValue("reasoning"))?,
            fast: value.provider.fast,
            service_tier: match value.provider.service_tier {
                wit::ServiceTierPreference::Off => trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                wit::ServiceTierPreference::Ultrafast => {
                    trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast
                }
            },
            parallel_tool_calls: value.provider.parallel_tool_calls,
            prompt_caching: value.provider.prompt_caching,
            routing: trogonai_harness_types::ProviderRouting::new(
                trogonai_harness_types::ProviderOrder::from_slugs(
                    value.provider.provider_order.iter().map(String::as_str),
                )
                .map_err(|_| ProviderConversionError::InvalidValue("provider-order"))?,
                value.provider.provider_strict,
            ),
        },
    })
}

fn duration_millis(duration: Duration, field: &'static str) -> Result<u64, ProviderConversionError> {
    u64::try_from(duration.as_millis()).map_err(|_| ProviderConversionError::OutOfRange(field))
}

fn tool_spec_to_wit(spec: &ToolSpec) -> Result<wit::ToolSpec, ProviderConversionError> {
    Ok(wit::ToolSpec {
        name: spec.name.as_str().to_owned(),
        description: spec.description.clone(),
        input_schema_json: serde_json::to_string(&spec.input_schema)
            .map_err(|_| ProviderConversionError::InvalidJson("input-schema-json"))?,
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

fn dynamic_tool_to_wit(tool: &DynamicFunctionTool) -> Result<wit::DynamicFunctionTool, ProviderConversionError> {
    Ok(wit::DynamicFunctionTool {
        name: tool.name.as_str().to_owned(),
        description: tool.description.clone(),
        input_schema_json: serde_json::to_string(&tool.input_schema)
            .map_err(|_| ProviderConversionError::InvalidJson("input-schema-json"))?,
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

fn tool_spec_from_wit(value: wit::ToolSpec) -> Result<ToolSpec, ProviderConversionError> {
    let input_schema = serde_json::from_str::<serde_json::Value>(&value.input_schema_json)
        .map_err(|_| ProviderConversionError::InvalidJson("input-schema-json"))?;
    if !input_schema.is_object() {
        return Err(ProviderConversionError::InvalidJson("input-schema-json"));
    }
    Ok(ToolSpec {
        name: ToolName::new(value.name).map_err(|_| ProviderConversionError::InvalidValue("tool-name"))?,
        description: value.description,
        input_schema,
        risk: match value.risk {
            wit::Risk::ReadOnly => ToolRisk::ReadOnly,
            wit::Risk::Reversible => ToolRisk::Reversible,
            wit::Risk::Irreversible => ToolRisk::Irreversible,
        },
        permission_target: match value.permission_target {
            wit::PermissionTarget::ToolName => PermissionTarget::ToolName,
            wit::PermissionTarget::PathExisting => PermissionTarget::PathExisting,
            wit::PermissionTarget::PathOptionalExisting => PermissionTarget::PathOptionalExisting,
            wit::PermissionTarget::PathCreateParent => PermissionTarget::PathCreateParent,
            wit::PermissionTarget::PathExistingParent => PermissionTarget::PathExistingParent,
            wit::PermissionTarget::CommandCwd => PermissionTarget::CommandCwd,
            wit::PermissionTarget::Url => PermissionTarget::Url,
        },
        permission_category: None,
    })
}

fn dynamic_tool_from_wit(value: wit::DynamicFunctionTool) -> Result<DynamicFunctionTool, ProviderConversionError> {
    let input_schema = serde_json::from_str::<serde_json::Value>(&value.input_schema_json)
        .map_err(|_| ProviderConversionError::InvalidJson("input-schema-json"))?;
    if !input_schema.is_object() {
        return Err(ProviderConversionError::InvalidJson("input-schema-json"));
    }
    Ok(DynamicFunctionTool {
        name: ToolName::new(value.name).map_err(|_| ProviderConversionError::InvalidValue("tool-name"))?,
        description: value.description,
        input_schema,
        mcp_binding: value
            .mcp_binding
            .map(|binding| {
                let digest: [u8; 32] = binding
                    .definition_digest
                    .try_into()
                    .map_err(|_| ProviderConversionError::InvalidValue("definition-digest"))?;
                Ok(McpToolBinding {
                    runtime_generation: binding.runtime_generation,
                    connection_generation: binding.connection_generation,
                    catalog_generation: binding.catalog_generation,
                    auth_generation: binding.auth_generation,
                    authority_id: binding.authority_id,
                    definition_digest: ContentHash::from_bytes(digest),
                })
            })
            .transpose()?,
    })
}

fn message_to_wit(message: &Message) -> Result<wit::Message, ProviderConversionError> {
    Ok(match message {
        Message::ExternalObservation { .. } | Message::ContextNote { .. } | Message::ContextSnapshot { .. } => {
            return Err(ProviderConversionError::InvalidValue("unprojected-context"));
        }
        Message::System { content } => wit::Message::System(content.clone()),
        Message::User { content, images } => wit::Message::User(wit::UserMessage {
            content: content.clone(),
            images: images
                .iter()
                .map(|image| {
                    if image.snapshot_path.is_some() != image.snapshot_sha256.is_some()
                        || image.path.is_empty()
                        || image.media_type.is_empty()
                    {
                        return Err(ProviderConversionError::InvalidValue("image-attachment"));
                    }
                    Ok(wit::ImageAttachment {
                        id: u32::try_from(image.id).map_err(|_| ProviderConversionError::OutOfRange("image-id"))?,
                        path: image.path.clone(),
                        media_type: image.media_type.clone(),
                        snapshot_path: image.snapshot_path.clone(),
                        snapshot_sha256: image.snapshot_sha256.clone(),
                    })
                })
                .collect::<Result<_, _>>()?,
        }),
        Message::PermissionFeedback { content, tool_call_id } => {
            wit::Message::PermissionFeedback(wit::PermissionFeedback {
                content: content.clone(),
                tool_call_id: tool_call_id.as_ref().map(|id| id.as_str().to_owned()),
            })
        }
        Message::Assistant {
            content,
            tool_calls,
            provider_replay,
            standalone_response,
        } => wit::Message::Assistant(wit::AssistantMessage {
            content: content.clone(),
            tool_calls: tool_calls.iter().map(tool_call_to_wit).collect::<Result<_, _>>()?,
            provider_replay: provider_replay.as_ref().map(provider_replay_to_wit).transpose()?,
            standalone_response: *standalone_response,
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
            content: content.clone(),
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
                        .map(|image| {
                            validate_tool_image(&image.data, &image.mime_type)?;
                            Ok(wit::ToolOutputImage {
                                data_base64: image.data.clone(),
                                media_type: image.mime_type.clone(),
                            })
                        })
                        .collect::<Result<Vec<_>, ProviderConversionError>>()
                })
                .transpose()?
                .unwrap_or_default(),
            output_fragments: memory
                .as_ref()
                .map(|memory| {
                    memory
                        .output_fragments()
                        .iter()
                        .map(tool_output_fragment_to_wit)
                        .collect()
                })
                .unwrap_or_default(),
        }),
    })
}

fn message_from_wit(value: wit::Message) -> Result<Message, ProviderConversionError> {
    Ok(match value {
        wit::Message::System(content) => Message::System { content },
        wit::Message::User(value) => Message::User {
            content: value.content,
            images: value
                .images
                .into_iter()
                .map(|image| {
                    if image.snapshot_path.is_some() != image.snapshot_sha256.is_some()
                        || image.path.is_empty()
                        || image.media_type.is_empty()
                    {
                        return Err(ProviderConversionError::InvalidValue("image-attachment"));
                    }
                    Ok(ImageAttachment {
                        id: usize::try_from(image.id).map_err(|_| ProviderConversionError::OutOfRange("image-id"))?,
                        path: image.path,
                        media_type: image.media_type,
                        snapshot_path: image.snapshot_path,
                        snapshot_sha256: image.snapshot_sha256,
                    })
                })
                .collect::<Result<_, _>>()?,
        },
        wit::Message::PermissionFeedback(value) => Message::PermissionFeedback {
            content: value.content,
            tool_call_id: value
                .tool_call_id
                .map(ToolCallId::new)
                .transpose()
                .map_err(|_| ProviderConversionError::InvalidValue("tool-call-id"))?,
        },
        wit::Message::Assistant(value) => Message::Assistant {
            content: value.content,
            tool_calls: value
                .tool_calls
                .into_iter()
                .map(tool_call_from_wit)
                .collect::<Result<_, _>>()?,
            provider_replay: value.provider_replay.map(provider_replay_from_wit).transpose()?,
            standalone_response: value.standalone_response,
        },
        wit::Message::ToolResult(value) => {
            let memory = if value.images.is_empty() && value.output_fragments.is_empty() {
                None
            } else {
                Some(
                    ToolResultMemory::inline(value.content.len(), value.content.len(), false)
                        .carrying(
                            value
                                .images
                                .into_iter()
                                .map(|image| {
                                    validate_tool_image(&image.data_base64, &image.media_type)?;
                                    Ok(ToolImage {
                                        data: image.data_base64,
                                        mime_type: image.media_type,
                                    })
                                })
                                .collect::<Result<Vec<_>, ProviderConversionError>>()?,
                        )
                        .carrying_output_fragments(
                            value
                                .output_fragments
                                .into_iter()
                                .map(tool_output_fragment_from_wit)
                                .collect::<Result<_, _>>()?,
                        ),
                )
            };
            Message::ToolResult {
                tool_call_id: ToolCallId::new(value.tool_call_id)
                    .map_err(|_| ProviderConversionError::InvalidValue("tool-call-id"))?,
                tool_name: ToolName::new(value.tool_name)
                    .map_err(|_| ProviderConversionError::InvalidValue("tool-name"))?,
                content: value.content,
                status: match value.status {
                    wit::ToolStatus::Success => ToolStatus::Success,
                    wit::ToolStatus::Error => ToolStatus::Error,
                    wit::ToolStatus::Cancelled => ToolStatus::Cancelled,
                    wit::ToolStatus::Denied => ToolStatus::Denied,
                },
                memory,
                created_at: None,
            }
        }
    })
}

fn validate_tool_image(data_base64: &str, media_type: &str) -> Result<(), ProviderConversionError> {
    trogonai_harness_images::validate_image(data_base64, media_type)
        .map_err(|_| ProviderConversionError::InvalidValue("tool-output-image"))
}

fn provider_replay_from_wit(value: wit::ProviderReplay) -> Result<ProviderReplay, ProviderConversionError> {
    if value.parts_json.len() > ProviderReplay::MAX_BYTES
        || !matches!(
            serde_json::from_str::<serde_json::Value>(&value.parts_json),
            Ok(serde_json::Value::Array(_))
        )
    {
        return Err(ProviderConversionError::InvalidJson("provider-replay"));
    }
    Ok(ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::parse(&value.provider).ok_or(ProviderConversionError::InvalidValue("provider"))?,
            model: ModelId::new(value.model).map_err(|_| ProviderConversionError::InvalidValue("model"))?,
        },
        parts_json: value.parts_json,
    })
}

fn tool_output_fragment_from_wit(
    value: wit::ToolOutputFragment,
) -> Result<ToolOutputFragment, ProviderConversionError> {
    match value {
        wit::ToolOutputFragment::Json(value) => ToolStructuredContent::parse(&value)
            .map(ToolOutputFragment::Json)
            .map_err(|_| ProviderConversionError::InvalidJson("tool-output-fragment")),
        wit::ToolOutputFragment::LinkedResource(value) => {
            ToolLinkedResource::new(value.uri, value.media_type, value.text)
                .map(ToolOutputFragment::LinkedResource)
                .map_err(|_| ProviderConversionError::InvalidValue("linked-resource"))
        }
    }
}

fn tool_output_fragment_to_wit(fragment: &ToolOutputFragment) -> wit::ToolOutputFragment {
    match fragment {
        ToolOutputFragment::Json(value) => wit::ToolOutputFragment::Json(value.value().to_string()),
        ToolOutputFragment::LinkedResource(resource) => wit::ToolOutputFragment::LinkedResource(wit::LinkedResource {
            uri: resource.uri().to_owned(),
            media_type: resource.media_type().map(str::to_owned),
            text: resource.text().map(str::to_owned),
        }),
    }
}

fn provider_replay_to_wit(replay: &ProviderReplay) -> Result<wit::ProviderReplay, ProviderConversionError> {
    if replay.parts_json.len() > ProviderReplay::MAX_BYTES {
        return Err(ProviderConversionError::InvalidJson("provider-replay"));
    }
    if !matches!(
        serde_json::from_str::<serde_json::Value>(&replay.parts_json),
        Ok(serde_json::Value::Array(_))
    ) {
        return Err(ProviderConversionError::InvalidJson("provider-replay"));
    }
    Ok(wit::ProviderReplay {
        provider: replay.source.provider.label().to_owned(),
        model: replay.source.model.as_str().to_owned(),
        parts_json: replay.parts_json.clone(),
    })
}

fn tool_call_to_wit(call: &ToolCall) -> Result<wit::ToolCall, ProviderConversionError> {
    if !call.arguments_are_wellformed() {
        return Err(ProviderConversionError::InvalidJson("tool-arguments"));
    }
    Ok(wit::ToolCall {
        id: call.id.as_str().to_owned(),
        name: call.name.as_str().to_owned(),
        arguments_json: call.arguments_json.clone(),
        provenance: match &call.provenance {
            Provenance::Local => wit::ToolProvenance::Local,
            Provenance::ProviderExecuted { result } => wit::ToolProvenance::ProviderExecuted(result.clone()),
        },
        provisional_id: call.provisional_id.as_ref().map(|id| id.as_str().to_owned()),
    })
}

/// Converts a generated WIT completion into the native provider value.
pub fn completion_from_wit(outcome: wit::TurnOutcome) -> Result<ProviderCompletion, ProviderConversionError> {
    if outcome
        .provider_state_json
        .as_deref()
        .is_some_and(|value| serde_json::from_str::<serde_json::Value>(value).is_err())
    {
        return Err(ProviderConversionError::InvalidJson("provider-state-json"));
    }
    let billing = outcome.billing.map(billing_from_wit).transpose()?;
    Ok(ProviderCompletion {
        content: outcome.content,
        tool_calls: outcome
            .tool_calls
            .into_iter()
            .map(tool_call_from_wit)
            .collect::<Result<_, _>>()?,
        generation_id: outcome
            .generation_id
            .map(|id| GenerationId::parse(&id).map_err(|_| ProviderConversionError::InvalidValue("generation-id")))
            .transpose()?,
        served_service_tier: outcome.served_service_tier.map(served_tier_from_wit),
        served_provider: outcome
            .served_provider
            .and_then(|name| trogonai_harness_types::ServedProvider::parse(&name).ok()),
        usage: ProviderUsage {
            input_tokens: outcome.usage.input_tokens,
            output_tokens: outcome.usage.output_tokens,
            cache_read_tokens: outcome.usage.cache_read_tokens,
            cache_write_tokens: outcome.usage.cache_write_tokens,
            reasoning_tokens: outcome.usage.reasoning_tokens,
            charged_micros: None,
        },
        billing,
        generation_metadata_invalid: outcome.generation_metadata_invalid,
        delivery_ambiguous: outcome.delivery_ambiguous,
        provider_result_fault: outcome.provider_result_fault.map(fault_from_wit),
        provider_failure_cause: outcome.provider_failure_cause.map(|cause| match cause {
            wit::ProviderFailureCause::GatewayStreamTimeout => ProviderFailureCause::GatewayStreamTimeout,
            wit::ProviderFailureCause::NonRetryable => ProviderFailureCause::NonRetryable,
            wit::ProviderFailureCause::RateLimited => ProviderFailureCause::RateLimited,
            wit::ProviderFailureCause::MalformedAnswer => ProviderFailureCause::MalformedAnswer,
            wit::ProviderFailureCause::QuotaExhausted => ProviderFailureCause::QuotaExhausted,
        }),
        provider_failure_detail: outcome.provider_failure_detail,
        provider_state_json: outcome.provider_state_json,
        finish_reason: outcome.finish_reason.map(|reason| match reason {
            wit::FinishReason::Stop => FinishReason::Stop,
            wit::FinishReason::ToolCalls => FinishReason::ToolCalls,
            wit::FinishReason::Length => FinishReason::Length,
            wit::FinishReason::ContentFilter => FinishReason::ContentFilter,
            wit::FinishReason::ProviderError => FinishReason::ProviderError,
            wit::FinishReason::Other => FinishReason::Other,
        }),
    })
}

/// Converts a native completion into the provider ABI without dropping billing or fault state.
pub fn completion_to_wit(outcome: &ProviderCompletion) -> Result<wit::TurnOutcome, ProviderConversionError> {
    if outcome
        .provider_state_json
        .as_deref()
        .is_some_and(|value| serde_json::from_str::<serde_json::Value>(value).is_err())
    {
        return Err(ProviderConversionError::InvalidJson("provider-state-json"));
    }
    Ok(wit::TurnOutcome {
        content: outcome.content.clone(),
        tool_calls: outcome
            .tool_calls
            .iter()
            .map(tool_call_to_wit)
            .collect::<Result<_, _>>()?,
        generation_id: outcome.generation_id.as_ref().map(ToString::to_string),
        served_provider: outcome.served_provider.as_ref().map(ToString::to_string),
        served_service_tier: outcome.served_service_tier.map(served_tier_to_wit),
        usage: wit::ProviderUsage {
            input_tokens: outcome.usage.input_tokens,
            output_tokens: outcome.usage.output_tokens,
            cache_read_tokens: outcome.usage.cache_read_tokens,
            cache_write_tokens: outcome.usage.cache_write_tokens,
            reasoning_tokens: outcome.usage.reasoning_tokens,
        },
        billing: outcome.billing.as_ref().map(|billing| wit::Billing {
            created_at_millis: billing.created_at.as_millis(),
            model: billing.model.as_str().to_owned(),
            total_cost: billing.total_cost,
            input_tokens: billing.input_tokens,
            output_tokens: billing.output_tokens,
            cache_read_tokens: billing.cache_read_tokens,
            cache_write_tokens: billing.cache_write_tokens,
            reasoning_tokens: billing.reasoning_tokens,
            billable_web_search_calls: billing.billable_web_search_calls,
        }),
        generation_metadata_invalid: outcome.generation_metadata_invalid,
        delivery_ambiguous: outcome.delivery_ambiguous,
        provider_result_fault: outcome.provider_result_fault.map(|fault| match fault {
            ProviderResultFault::Identity(ToolIdentityFault::Absent) => wit::ProviderResultFault::IdentityAbsent,
            ProviderResultFault::Identity(ToolIdentityFault::Empty) => wit::ProviderResultFault::IdentityEmpty,
            ProviderResultFault::Identity(ToolIdentityFault::WrongType) => wit::ProviderResultFault::IdentityWrongType,
            ProviderResultFault::Unmatched => wit::ProviderResultFault::Unmatched,
            ProviderResultFault::Ambiguous => wit::ProviderResultFault::Ambiguous,
            ProviderResultFault::MissingResult => wit::ProviderResultFault::MissingResult,
            ProviderResultFault::IncompleteStreamedInput => wit::ProviderResultFault::IncompleteStreamedInput,
            ProviderResultFault::InvalidToolInput => wit::ProviderResultFault::InvalidToolInput,
            ProviderResultFault::ConflictingToolName => wit::ProviderResultFault::ConflictingToolName,
            ProviderResultFault::MalformedProviderExecuted => wit::ProviderResultFault::MalformedProviderExecuted,
            ProviderResultFault::ProvenanceContradiction => wit::ProviderResultFault::ProvenanceContradiction,
            ProviderResultFault::MalformedPreliminary => wit::ProviderResultFault::MalformedPreliminary,
            ProviderResultFault::DuplicateResult => wit::ProviderResultFault::DuplicateResult,
        }),
        provider_failure_cause: outcome.provider_failure_cause.map(|cause| match cause {
            ProviderFailureCause::GatewayStreamTimeout => wit::ProviderFailureCause::GatewayStreamTimeout,
            ProviderFailureCause::NonRetryable => wit::ProviderFailureCause::NonRetryable,
            ProviderFailureCause::RateLimited => wit::ProviderFailureCause::RateLimited,
            ProviderFailureCause::MalformedAnswer => wit::ProviderFailureCause::MalformedAnswer,
            ProviderFailureCause::QuotaExhausted => wit::ProviderFailureCause::QuotaExhausted,
        }),
        provider_failure_detail: outcome.provider_failure_detail.clone(),
        provider_state_json: outcome.provider_state_json.clone(),
        finish_reason: outcome.finish_reason.map(|reason| match reason {
            FinishReason::Stop => wit::FinishReason::Stop,
            FinishReason::ToolCalls => wit::FinishReason::ToolCalls,
            FinishReason::Length => wit::FinishReason::Length,
            FinishReason::ContentFilter => wit::FinishReason::ContentFilter,
            FinishReason::ProviderError => wit::FinishReason::ProviderError,
            FinishReason::Other => wit::FinishReason::Other,
        }),
    })
}

/// Converts one native stream item into the fallible provider ABI item.
pub fn event_to_wit(value: StreamEvent) -> Result<wit::StreamEvent, ProviderConversionError> {
    Ok(match value {
        StreamEvent::Content(value) => wit::StreamEvent::Content(value),
        StreamEvent::Reasoning(value) => wit::StreamEvent::Reasoning(value),
        StreamEvent::ToolCallStarted { id, name } => wit::StreamEvent::ToolCallStarted(wit::ToolCallStarted {
            id: id.into_string(),
            name: name.into_string(),
        }),
        StreamEvent::ToolArguments { id, chunk } => wit::StreamEvent::ToolArguments(wit::ToolArgumentsChunk {
            id: id.into_string(),
            chunk,
        }),
        StreamEvent::Finished(outcome) => wit::StreamEvent::Finished(completion_to_wit(&outcome)?),
    })
}

/// Describes one catalog entry to a guest, with the windows it left unstated as zero.
pub fn model_capabilities_to_wit(entry: CatalogEntry) -> wit::ModelCapabilities {
    wit::ModelCapabilities {
        model: entry.id.to_string(),
        reasoning: entry.has_reasoning,
        reasoning_efforts: entry.reasoning_efforts.iter().map(ToString::to_string).collect(),
        fast_mode: entry.supports_fast_mode,
        premium_latency: match entry.premium_latency {
            trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown => {
                wit::PremiumLatencyCapability::Unknown
            }
            trogonai_harness_types::service_tier::PremiumLatencyCapability::Unsupported => {
                wit::PremiumLatencyCapability::Unsupported
            }
            trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast => {
                wit::PremiumLatencyCapability::Ultrafast
            }
        },
        tool_use: entry.has_tool_use,
        vision: entry.has_vision,
        file_input: entry.has_file_input,
        web_search: entry.has_web_search,
        explicit_caching: entry.has_explicit_caching,
        implicit_caching: entry.has_implicit_caching,
        context_window: entry.context_window,
        max_output_tokens: entry.max_tokens,
    }
}

/// Converts a native provider failure while retaining retry and delivery evidence.
pub fn error_to_wit(value: ProviderError) -> wit::ProviderError {
    match value {
        ProviderError::Unauthorized(message) => wit::ProviderError::Unauthorized(message),
        ProviderError::QuotaExhausted => wit::ProviderError::Upstream(wit::UpstreamError {
            status: 429,
            message: ProviderError::QUOTA_EXHAUSTED_BODY.to_owned(),
        }),
        ProviderError::RateLimited { retry_after } => wit::ProviderError::RateLimited(wit::RateLimited {
            retry_after_millis: retry_after.and_then(|value| u64::try_from(value.as_millis()).ok()),
        }),
        ProviderError::BadRequest(message) => wit::ProviderError::BadRequest(message),
        ProviderError::Upstream { status, message } => {
            wit::ProviderError::Upstream(wit::UpstreamError { status, message })
        }
        ProviderError::Transport { message, failure } => wit::ProviderError::Transport(wit::TransportError {
            message,
            failure: wit::NetworkFailure {
                cause: match failure.cause {
                    NetworkFailureCause::TransportInterrupted => wit::NetworkFailureCause::TransportInterrupted,
                    NetworkFailureCause::SystemResumed => wit::NetworkFailureCause::SystemResumed,
                    NetworkFailureCause::ConnectivityLost => wit::NetworkFailureCause::ConnectivityLost,
                    NetworkFailureCause::StreamStalled => wit::NetworkFailureCause::StreamStalled,
                },
                delivery: match failure.delivery {
                    Delivery::DefinitelyUnsent => wit::Delivery::DefinitelyUnsent,
                    Delivery::PossiblySent => wit::Delivery::PossiblySent,
                },
            },
        }),
        // The component contract has no name for this. A malformed answer is the
        // one failure it has that a guest neither retries nor counts as unbilled.
        ProviderError::OutcomeUnknown(_) => wit::ProviderError::Malformed(value.to_string()),
        ProviderError::Malformed(message) => wit::ProviderError::Malformed(message),
        ProviderError::Cancelled => wit::ProviderError::Cancelled,
    }
}

fn billing_from_wit(value: wit::Billing) -> Result<Billing, ProviderConversionError> {
    if !value.total_cost.is_finite() || value.total_cost < 0.0 {
        return Err(ProviderConversionError::InvalidValue("total-cost"));
    }
    Ok(Billing {
        created_at: GatewayTimestamp::from_millis(value.created_at_millis),
        model: ModelId::new(value.model).map_err(|_| ProviderConversionError::InvalidValue("billing-model"))?,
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

fn tool_call_from_wit(value: wit::ToolCall) -> Result<ToolCall, ProviderConversionError> {
    let id = ToolCallId::new(value.id).map_err(|_| ProviderConversionError::InvalidValue("tool-call-id"))?;
    let name = ToolName::new(value.name).map_err(|_| ProviderConversionError::InvalidValue("tool-name"))?;
    let provisional_id = value
        .provisional_id
        .map(|id| ToolCallId::new(id).map_err(|_| ProviderConversionError::InvalidValue("provisional-id")))
        .transpose()?;
    let mut call = match value.provenance {
        wit::ToolProvenance::Local => ToolCall::local(id, name, value.arguments_json),
        wit::ToolProvenance::ProviderExecuted(result) => {
            ToolCall::provider_executed(id, name, value.arguments_json, result)
        }
    };
    call.provisional_id = provisional_id;
    if !call.arguments_are_wellformed() {
        return Err(ProviderConversionError::InvalidJson("tool-arguments"));
    }
    Ok(call)
}

/// Converts a generated WIT error while preserving retry and delivery state.
pub fn error_from_wit(value: wit::ProviderError) -> ProviderError {
    match value {
        wit::ProviderError::Unauthorized(message) => ProviderError::Unauthorized(message),
        wit::ProviderError::RateLimited(value) => ProviderError::RateLimited {
            retry_after: value.retry_after_millis.map(Duration::from_millis),
        },
        wit::ProviderError::BadRequest(message) => ProviderError::BadRequest(message),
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
        wit::ProviderError::Malformed(message) => ProviderError::Malformed(message),
        wit::ProviderError::Cancelled => ProviderError::Cancelled,
    }
}

fn served_tier_from_wit(tier: wit::ServedServiceTier) -> trogonai_harness_types::service_tier::ServedServiceTier {
    match tier {
        wit::ServedServiceTier::Standard => Tier::Standard,
        wit::ServedServiceTier::Flex => Tier::Flex,
        wit::ServedServiceTier::Priority => Tier::Priority,
        wit::ServedServiceTier::Ultrafast => Tier::Ultrafast,
    }
}

fn served_tier_to_wit(tier: trogonai_harness_types::service_tier::ServedServiceTier) -> wit::ServedServiceTier {
    match tier {
        Tier::Standard => wit::ServedServiceTier::Standard,
        Tier::Flex => wit::ServedServiceTier::Flex,
        Tier::Priority => wit::ServedServiceTier::Priority,
        Tier::Ultrafast => wit::ServedServiceTier::Ultrafast,
    }
}
