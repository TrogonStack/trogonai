//! The `vision` tool as it is advertised, decided about, and called.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use trogonai_harness_contracts::presentation::{CallPresentation, LabelArgKind};
use trogonai_harness_contracts::tool::PermissionTarget;
use trogonai_harness_contracts::{ApprovalPolicy, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_types::{ToolActivityKind, ToolName};

use crate::vision::request::{VisionRequest, VisionRequestError, parse_vision_request};

pub use crate::vision::constants::NO_VISION_RUNTIME;
use crate::vision::constants::{FOCUS_DESCRIPTION, IMAGE_IDS_DESCRIPTION, PATHS_DESCRIPTION, VISION_DESCRIPTION};

/// A call the arguments were never a Vision request.
fn invalid_arguments(error: VisionRequestError) -> String {
    format!(
        "vision arguments are invalid: {}. {}",
        error.label(),
        error.correction()
    )
}

/// Whatever looks at the images a Vision call names.
///
/// Here it is handed to the tool, because the two things it needs beyond the request, the turn
/// to bill and the images the turn has authorized, are the assembling caller's to hold and are
/// on nothing a tool is given.
#[async_trait]
pub trait VisionProvider: Send + Sync {
    /// Answers `request` with the evidence the images carry.
    ///
    /// # Errors
    ///
    /// [`ToolError`] when the call could not be answered, which the model is
    /// shown in place of evidence.
    async fn describe(&self, request: &VisionRequest, context: &ToolContext) -> Result<ToolOutcome, ToolError>;
}

/// Inspects images the turn has authorized.
pub struct VisionTool {
    spec: ToolSpec,
    provider: Option<Arc<dyn VisionProvider>>,
}

impl std::fmt::Debug for VisionTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VisionTool")
            .field("provider", &self.provider.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for VisionTool {
    fn default() -> Self {
        Self::new()
    }
}

/// A JSON Schema property that fixes only its type.
#[derive(Serialize)]
struct TypeOnly {
    #[serde(rename = "type")]
    kind: &'static str,
}

/// A JSON Schema array property.
#[derive(Serialize)]
struct ListProperty {
    #[serde(rename = "type")]
    kind: &'static str,
    description: &'static str,
    #[serde(rename = "minItems")]
    min_items: usize,
    items: TypeOnly,
}

/// The JSON Schema string property naming what to look for.
#[derive(Serialize)]
struct FocusProperty {
    #[serde(rename = "type")]
    kind: &'static str,
    description: &'static str,
    #[serde(rename = "minLength")]
    min_length: usize,
}

/// The properties of the tool input.
#[derive(Serialize)]
struct InputProperties {
    image_ids: ListProperty,
    paths: ListProperty,
    focus: FocusProperty,
}

/// The schema of the tool input.
#[derive(Serialize)]
struct InputSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: InputProperties,
    #[serde(rename = "additionalProperties")]
    additional_properties: bool,
    #[serde(rename = "minProperties")]
    min_properties: usize,
    #[serde(rename = "maxProperties")]
    max_properties: usize,
    required: [&'static str; 1],
}

impl VisionTool {
    /// The tool as it ships, with no image runtime behind it.
    #[must_use]
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            fallible_new,
            reason = "the tool name is a shipped literal that is a valid tool name, so the expectation cannot fail for any caller"
        )
    )]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new("vision".to_owned()).expect("a shipped tool name is a tool name"),
                description: VISION_DESCRIPTION.to_owned(),
                input_schema: serde_json::to_value(InputSchema {
                    kind: "object",
                    properties: InputProperties {
                        image_ids: ListProperty {
                            kind: "array",
                            description: IMAGE_IDS_DESCRIPTION,
                            min_items: 1,
                            items: TypeOnly { kind: "integer" },
                        },
                        paths: ListProperty {
                            kind: "array",
                            description: PATHS_DESCRIPTION,
                            min_items: 1,
                            items: TypeOnly { kind: "string" },
                        },
                        focus: FocusProperty {
                            kind: "string",
                            description: FOCUS_DESCRIPTION,
                            min_length: 1,
                        },
                    },
                    additional_properties: false,
                    min_properties: 2,
                    max_properties: 2,
                    required: ["focus"],
                })
                .unwrap_or(serde_json::Value::Null),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
            },
            provider: None,
        }
    }

    /// The same tool, looking through `provider`.
    #[must_use]
    pub fn describing_with(mut self, provider: Arc<dyn VisionProvider>) -> Self {
        self.provider = Some(provider);
        self
    }
}

#[async_trait(?Send)]
impl Tool for VisionTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn is_advertised(&self) -> bool {
        false
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Read)
            .labelled("Inspecting", "Inspected")
            .naming(LabelArgKind::None, "images")
    }

    fn approval_policy(&self) -> ApprovalPolicy {
        ApprovalPolicy::AskOnly
    }

    fn requires_approval(&self) -> bool {
        true
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let request = parse_vision_request(&arguments.to_string())
            .map_err(|error| ToolError::Failed(invalid_arguments(error)))?;
        let Some(provider) = self.provider.as_ref() else {
            return Err(ToolError::Failed(NO_VISION_RUNTIME.to_owned()));
        };
        provider.describe(&request, context).await
    }
}

#[cfg(test)]
mod tests;
