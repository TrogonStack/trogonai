//! Typed conversions for the contract-only configured MCP client role.

use serde_json::{Map, Value};
use trogonai_harness_mcp::call_result::{InputRequired, LegacyUrlPhase};
use trogonai_harness_mcp::elicitation::{Mode, Wire};
use trogonai_harness_mcp::features::{common, prompts, resources, tools};
use trogonai_harness_mcp::mrtr::{self, RequestPayload};
use trogonai_harness_mcp::runtime::ToolSchemaResult;
use trogonai_harness_mcp::selected_schema;
use trogonai_harness_mcp::server_runtime::catalog::McpTool;
use trogonai_harness_types::McpToolBinding;

use crate::mcp_client_component::trogonstack::trogonai_mcp::{client as wit_client, types as wit};

/// A native MCP value could not be represented faithfully by the component ABI.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpConversionError {
    /// A serializer-backed JSON field was no longer valid JSON.
    #[error("MCP JSON field `{0}` is invalid")]
    InvalidJson(&'static str),
    /// A validated content item no longer matched its retained content kind.
    #[error("MCP content is invalid")]
    InvalidContent,
    /// The configured-client ABI does not expose this interactive request shape.
    #[error("MCP input request `{0}` is unsupported by this component role")]
    UnsupportedInputRequest(&'static str),
}

/// One selected tool's retained definition and bounded model advertisement.
pub struct SelectedToolProjection {
    /// The original wire definition plus its model-facing alias and binding epochs.
    pub info: wit_client::SelectedToolInfo,
    /// The bounded schema projection the model receives.
    pub advertisement: wit_client::Advertisement,
}

/// Host-retained continuation data derived from a validated native input request.
///
/// This is deliberately not a transport value. A future adapter may place it
/// behind an owned WIT resource without exposing the opaque retry state to a guest.
pub struct ContinuationData {
    /// The supported questions a guest may present.
    pub requests: Vec<wit::ElicitationRequest>,
    /// Opaque server state that must be replayed unchanged by the host.
    pub request_state_json: Option<String>,
    /// Whether the legacy retry must omit response data.
    pub legacy_retry_without_responses: bool,
    /// The phase of a legacy URL interaction.
    pub legacy_url_phase: LegacyUrlPhase,
}

/// Projects a retained native tool into the generated selected-tool bindings.
///
/// The original name stays in the wire definition while the prefixed name is
/// the alias shown to the model. The native projection applies instruction and
/// selected-schema limits before either a selected or rejected payload crosses
/// the component boundary.
#[must_use]
pub fn selected_tool_to_wit(
    tool: &McpTool,
    binding: McpToolBinding,
    limits: selected_schema::Limits<'_>,
) -> SelectedToolProjection {
    let projected = selected_schema::project(tool, tool.server_instructions.as_deref(), limits);
    let payload = projected.payload();
    let advertisement_payload = wit_client::AdvertisementPayload {
        model_output: payload.model_output.clone(),
        notice: payload.notice.clone(),
    };
    let advertisement = match projected {
        ToolSchemaResult::Selected(_) => wit_client::Advertisement::Selected(advertisement_payload),
        ToolSchemaResult::Rejected(_) => wit_client::Advertisement::Rejected(advertisement_payload),
    };

    SelectedToolProjection {
        info: wit_client::SelectedToolInfo {
            advertised_name: tool.prefixed_name.clone(),
            server: wit_client::ServerId {
                value: tool.server_name.clone(),
            },
            definition: wit::McpTool {
                name: tool.original_name.clone(),
                title: tool.title.clone(),
                description: tool.description.clone(),
                input_schema_json: tool.input_schema_json.clone(),
                output_schema_json: tool.output_schema_json.clone(),
                icons_json: tool.icons_json.clone(),
                annotations_json: tool.annotations_json.clone(),
                metadata_json: tool.metadata_json.clone(),
            },
            runtime_generation: binding.runtime_generation,
            connection_generation: binding.connection_generation,
            catalog_generation: binding.catalog_generation,
            auth_generation: binding.auth_generation,
            authority_id: binding.authority_id,
            definition_digest: binding.definition_digest.as_bytes().to_vec(),
        },
        advertisement,
    }
}

/// Converts a validated native tool page into generated WIT bindings.
#[must_use]
pub fn tool_page_to_wit(page: &tools::Page) -> wit::ToolPage {
    wit::ToolPage {
        tools: page
            .tools
            .iter()
            .map(|tool| wit::McpTool {
                name: tool.name.clone(),
                title: tool.title.clone(),
                description: tool.description.clone(),
                input_schema_json: tool.input_schema_json.clone(),
                output_schema_json: tool.output_schema_json.clone(),
                icons_json: tool.icons_json.clone(),
                annotations_json: tool.annotations_json.clone(),
                metadata_json: tool.metadata_json.clone(),
            })
            .collect(),
        next_cursor: page.next_cursor.clone(),
    }
}

/// Converts a validated native resource page into generated WIT bindings.
#[must_use]
pub fn resource_page_to_wit(page: &resources::ResourcePage) -> wit::ResourcePage {
    wit::ResourcePage {
        items: page
            .items
            .iter()
            .map(|item| wit::ResourceDescriptor {
                uri: item.uri.clone(),
                name: item.name.clone(),
                title: item.title.clone(),
                description: item.description.clone(),
                mime_type: item.mime_type.clone(),
                size: item.size,
                icons_json: item.icons_json.clone(),
                annotations_json: item.annotations_json.clone(),
                metadata_json: item.metadata_json.clone(),
            })
            .collect(),
        next_cursor: page.next_cursor.clone(),
    }
}

/// Converts a validated native resource-template page into generated bindings.
#[must_use]
pub fn template_page_to_wit(page: &resources::TemplatePage) -> wit::TemplatePage {
    wit::TemplatePage {
        items: page
            .items
            .iter()
            .map(|item| wit::ResourceTemplate {
                uri_template: item.uri_template.clone(),
                name: item.name.clone(),
                title: item.title.clone(),
                description: item.description.clone(),
                mime_type: item.mime_type.clone(),
                icons_json: item.icons_json.clone(),
                annotations_json: item.annotations_json.clone(),
                metadata_json: item.metadata_json.clone(),
            })
            .collect(),
        next_cursor: page.next_cursor.clone(),
    }
}

/// Converts a validated native prompt page into generated WIT bindings.
#[must_use]
pub fn prompt_page_to_wit(page: &prompts::Page) -> wit::PromptPage {
    wit::PromptPage {
        prompts: page
            .prompts
            .iter()
            .map(|prompt| wit::Prompt {
                name: prompt.name.clone(),
                title: prompt.title.clone(),
                description: prompt.description.clone(),
                arguments: prompt
                    .arguments
                    .iter()
                    .map(|argument| wit::PromptArgument {
                        name: argument.name.clone(),
                        description: argument.description.clone(),
                        required: argument.required,
                    })
                    .collect(),
                icons_json: prompt.icons_json.clone(),
                metadata_json: prompt.metadata_json.clone(),
            })
            .collect(),
        next_cursor: page.next_cursor.clone(),
    }
}

/// Converts native resource contents, decoding validated base64 blobs to bytes.
pub fn resource_contents_to_wit(
    contents: &[common::ResourceContent],
) -> Result<Vec<wit::ResourceContent>, McpConversionError> {
    contents.iter().map(resource_content_to_wit).collect()
}

/// Converts a serializer-backed native prompt rendering into rich WIT content.
pub fn prompt_result_to_wit(result: &prompts::GetResult) -> Result<wit::PromptResult, McpConversionError> {
    let messages = result
        .messages
        .iter()
        .map(|message| {
            let value: Value = serde_json::from_str(&message.content_json)
                .map_err(|_| McpConversionError::InvalidJson("prompt-content"))?;
            if content_kind(&value)? != message.content_kind {
                return Err(McpConversionError::InvalidContent);
            }
            Ok(wit::PromptMessage {
                role: match message.role {
                    prompts::Role::User => wit::Role::User,
                    prompts::Role::Assistant => wit::Role::Assistant,
                },
                content: vec![content_to_wit(&value)?],
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(wit::PromptResult {
        description: result.description.clone(),
        messages,
    })
}

/// Converts a serializer-backed native tool result into rich WIT content.
pub fn tool_result_to_wit(result: &tools::CompleteResult) -> Result<wit::ToolCallResult, McpConversionError> {
    let value: Value =
        serde_json::from_str(&result.result_json).map_err(|_| McpConversionError::InvalidJson("tool-result"))?;
    let fields = value
        .as_object()
        .ok_or(McpConversionError::InvalidJson("tool-result"))?;
    let content = fields
        .get("content")
        .and_then(Value::as_array)
        .ok_or(McpConversionError::InvalidContent)?
        .iter()
        .map(content_to_wit)
        .collect::<Result<_, _>>()?;

    Ok(wit::ToolCallResult {
        status: if result.is_error {
            wit::CallStatus::ToolFailure
        } else {
            wit::CallStatus::Success
        },
        content,
        structured_json: optional_json(fields, "structuredContent")?,
        metadata_json: optional_json(fields, "_meta")?,
        is_error: result.is_error,
    })
}

/// Parses native continuation JSON while retaining opaque retry state on the host.
///
/// Sampling and roots requests are rejected because the configured-client WIT
/// role exposes elicitation only. Silently dropping them would change what must
/// be answered before the operation can resume.
pub fn continuation_from_native(
    required: &InputRequired,
    wire: Wire,
    limits: &mrtr::Limits,
) -> Result<ContinuationData, McpConversionError> {
    let requests = mrtr::parse_request_json_for_wire(&required.input_requests_json, wire, limits)
        .map_err(|_| McpConversionError::InvalidJson("input-requests"))?
        .into_iter()
        .map(|request| match request.payload {
            RequestPayload::ElicitationCreate(value) => {
                let input = match value.mode {
                    Mode::Form => wit::ElicitationInput::Form(
                        value.requested_schema_json.ok_or(McpConversionError::InvalidContent)?,
                    ),
                    Mode::Url => wit::ElicitationInput::Url(value.url.ok_or(McpConversionError::InvalidContent)?),
                    Mode::Unknown => return Err(McpConversionError::InvalidContent),
                };
                Ok(wit::ElicitationRequest {
                    id: request.key,
                    message: value.message,
                    input,
                })
            }
            RequestPayload::SamplingCreateMessage(_) => {
                Err(McpConversionError::UnsupportedInputRequest("sampling/createMessage"))
            }
            RequestPayload::RootsList(_) => Err(McpConversionError::UnsupportedInputRequest("roots/list")),
        })
        .collect::<Result<_, _>>()?;

    Ok(ContinuationData {
        requests,
        request_state_json: required.request_state_json.clone(),
        legacy_retry_without_responses: required.legacy_retry_without_responses,
        legacy_url_phase: required.legacy_url_phase,
    })
}

fn resource_content_to_wit(content: &common::ResourceContent) -> Result<wit::ResourceContent, McpConversionError> {
    Ok(wit::ResourceContent {
        uri: content.uri.clone(),
        mime_type: content.mime_type.clone(),
        annotations_json: content.annotations_json.clone(),
        metadata_json: content.metadata_json.clone(),
        data: resource_data_to_wit(&content.data)?,
    })
}

fn resource_data_to_wit(data: &common::ResourceData) -> Result<wit::ResourceData, McpConversionError> {
    match data {
        common::ResourceData::Text(text) => Ok(wit::ResourceData::Text(text.clone())),
        common::ResourceData::Blob(data) => trogonai_harness_text::base64::decode(data)
            .map(wit::ResourceData::Blob)
            .map_err(|_| McpConversionError::InvalidContent),
    }
}

fn content_kind(value: &Value) -> Result<prompts::ContentKind, McpConversionError> {
    match value.get("type").and_then(Value::as_str) {
        Some("text") => Ok(prompts::ContentKind::Text),
        Some("image") => Ok(prompts::ContentKind::Image),
        Some("audio") => Ok(prompts::ContentKind::Audio),
        Some("resource_link") => Ok(prompts::ContentKind::ResourceLink),
        Some("resource") => Ok(prompts::ContentKind::Resource),
        _ => Err(McpConversionError::InvalidContent),
    }
}

fn content_to_wit(value: &Value) -> Result<wit::Content, McpConversionError> {
    let fields = value.as_object().ok_or(McpConversionError::InvalidContent)?;
    let annotations_json = optional_json(fields, "annotations")?;
    let metadata_json = optional_json(fields, "_meta")?;
    let content_value = match fields.get("type").and_then(Value::as_str) {
        Some("text") => wit::ContentValue::Text(required_string(fields, "text")?.to_owned()),
        Some("image") => wit::ContentValue::Image(binary_content(fields)?),
        Some("audio") => wit::ContentValue::Audio(binary_content(fields)?),
        Some("resource_link") => wit::ContentValue::ResourceLink(wit::ResourceLink {
            uri: required_string(fields, "uri")?.to_owned(),
            name: required_string(fields, "name")?.to_owned(),
            title: optional_string(fields, "title")?,
            description: optional_string(fields, "description")?,
            mime_type: optional_string(fields, "mimeType")?,
            size: fields
                .get("size")
                .map(|value| value.as_u64().ok_or(McpConversionError::InvalidContent))
                .transpose()?,
            icons_json: optional_json(fields, "icons")?,
        }),
        Some("resource") => {
            let resource = fields
                .get("resource")
                .and_then(Value::as_object)
                .ok_or(McpConversionError::InvalidContent)?;
            wit::ContentValue::Embedded(wit::EmbeddedResource {
                uri: required_string(resource, "uri")?.to_owned(),
                media_type: optional_string(resource, "mimeType")?,
                annotations_json: optional_json(resource, "annotations")?,
                metadata_json: optional_json(resource, "_meta")?,
                data: if let Some(text) = resource.get("text") {
                    wit::ResourceData::Text(text.as_str().ok_or(McpConversionError::InvalidContent)?.to_owned())
                } else {
                    wit::ResourceData::Blob(
                        trogonai_harness_text::base64::decode(required_string(resource, "blob")?)
                            .map_err(|_| McpConversionError::InvalidContent)?,
                    )
                },
            })
        }
        _ => return Err(McpConversionError::InvalidContent),
    };
    Ok(wit::Content {
        value: content_value,
        annotations_json,
        metadata_json,
    })
}

fn binary_content(fields: &Map<String, Value>) -> Result<wit::BinaryContent, McpConversionError> {
    Ok(wit::BinaryContent {
        media_type: required_string(fields, "mimeType")?.to_owned(),
        data: trogonai_harness_text::base64::decode(required_string(fields, "data")?)
            .map_err(|_| McpConversionError::InvalidContent)?,
    })
}

fn required_string<'value>(fields: &'value Map<String, Value>, name: &str) -> Result<&'value str, McpConversionError> {
    fields
        .get(name)
        .and_then(Value::as_str)
        .ok_or(McpConversionError::InvalidContent)
}

fn optional_string(fields: &Map<String, Value>, name: &str) -> Result<Option<String>, McpConversionError> {
    fields
        .get(name)
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or(McpConversionError::InvalidContent)
        })
        .transpose()
}

fn optional_json(fields: &Map<String, Value>, name: &'static str) -> Result<Option<String>, McpConversionError> {
    fields
        .get(name)
        .map(|value| serde_json::to_string(value).map_err(|_| McpConversionError::InvalidJson(name)))
        .transpose()
}
