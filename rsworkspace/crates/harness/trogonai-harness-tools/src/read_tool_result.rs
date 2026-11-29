//! What a `read_tool_result` call has to say before anything is read back.
//!
//! Reading the store itself belongs to `result_store.rs`, and reaches it here
//! through [`trogonai_harness_contracts::ToolResultStore`], because the store is the session's
//! and a call is served without knowing whose session it belongs to.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use async_trait::async_trait;

use trogonai_harness_contracts::{
    CallPresentation, LabelArgKind, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolResultFailure,
    ToolSpec,
};
use trogonai_harness_tooling::read_result_label;
use trogonai_harness_types::ToolActivityKind;

use crate::fs::Fields;

mod constants;
use constants::{DESCRIPTION, NO_STORE, NOT_FOUND_ADVICE, TOOL};
pub use constants::{READ_DEFAULT_BYTES, READ_MAX_BYTES, READ_TOOL_RESULT_RISK};

/// A call to read back a stored tool result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadToolResultInput {
    /// The handle the store knows the result by.
    pub handle: String,
    /// The first byte to read, counting from one.
    pub start_byte: usize,
    /// How many bytes to read from there.
    pub byte_count: usize,
    /// What to find in the result instead of reading a window of it.
    pub query: Option<String>,
}

/// Reads a `read_tool_result` call.
///
/// # Errors
///
/// Returns [`ToolError::InvalidArguments`] when the arguments are not an object,
/// when the handle is missing, wrongly typed or blank, or when a window field is
/// present without being a positive whole number.
pub fn decode(arguments: &serde_json::Value) -> Result<ReadToolResultInput, ToolError> {
    let fields = Fields::of(TOOL, arguments)?;

    let handle = fields.string("handle")?;
    let start_byte = fields.optional_integer("start_byte", 1, "positive")?;
    let byte_count = fields.optional_integer("byte_count", 1, "positive")?;
    let query = fields.optional_typed_string("query")?.map(str::to_owned);

    let handle = handle.trim_matches([' ', '\t', '\r', '\n']);
    if handle.is_empty() {
        return Err(ToolError::InvalidArguments(format!(
            "{TOOL} field \"handle\" must not be empty"
        )));
    }

    Ok(ReadToolResultInput {
        handle: handle.to_owned(),
        start_byte: start_byte.unwrap_or(1),
        byte_count: byte_count.map_or(READ_DEFAULT_BYTES, |count| count.min(READ_MAX_BYTES)),
        query,
    })
}

/// Goes back for a result the transcript kept only a preview of.
#[derive(Debug)]
pub struct ReadToolResultTool {
    spec: ToolSpec,
}

impl Default for ReadToolResultTool {
    fn default() -> Self {
        Self::new()
    }
}

impl ReadToolResultTool {
    /// Builds the tool with the spec the model is told.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name(TOOL),
                description: DESCRIPTION.into(),
                input_schema: ObjectSchema::open(
                    vec![
                        (
                            "handle",
                            Property::string("Stable handle from a prior tool_result_preview."),
                        ),
                        (
                            "start_byte",
                            Property::integer("Optional 1-based byte offset for range reads. Defaults to 1."),
                        ),
                        (
                            "byte_count",
                            Property::integer("Optional positive byte count for range reads. Bounded by the tool."),
                        ),
                        (
                            "query",
                            Property::string("Optional literal line query. When set, range fields are ignored."),
                        ),
                    ],
                    vec!["handle"],
                )
                .to_value(),
                risk: READ_TOOL_RESULT_RISK,
                permission_target: PermissionTarget::ToolName,
            },
        }
    }
}

#[async_trait(?Send)]
impl Tool for ReadToolResultTool {
    fn runs_in_parallel(&self) -> bool {
        true
    }

    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Read)
            .labelled("Reading", "Read")
            .naming(LabelArgKind::None, "tool result")
    }

    fn presentation_for(&self, arguments: &serde_json::Value) -> CallPresentation {
        read_result_label::presentation(arguments).unwrap_or_else(|| self.presentation())
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode(&arguments)?;
        let Some(store) = context.tool_result_store.as_ref() else {
            return Err(ToolError::Failed(NO_STORE.into()));
        };
        let answer = match &input.query {
            Some(query) => store.search(&input.handle, query).await,
            None => {
                store
                    .read_window(&input.handle, input.start_byte, input.byte_count)
                    .await
            }
        };
        answer
            .map(ToolOutcome::text)
            .map_err(|failure| ToolError::Failed(read_failure(&input.handle, &failure)))
    }
}

fn read_failure(handle: &str, failure: &ToolResultFailure) -> String {
    match failure {
        ToolResultFailure::HandleNotFound => {
            format!("{TOOL} failed for handle {handle}: {failure}. {NOT_FOUND_ADVICE}")
        }
        ToolResultFailure::Refused(_) => {
            format!("{TOOL} failed for handle {handle}: {failure}")
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tool_tests;
