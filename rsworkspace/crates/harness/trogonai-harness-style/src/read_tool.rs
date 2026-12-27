//! A `read` tool that returns the head of a file in the workspace.

mod constants;
mod image;
mod render;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::{
    CallPresentation, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::FileReadLimit;
use trogonai_harness_types::{ToolActivityKind, ToolName};

use crate::file_tool::{
    PATH_FIELD, fs_failure, line_count_property, number_property, object, object_schema, open_object_schema,
    optional_line_count, path, path_property, workspace_path,
};
use crate::output_shape::OutputShape;

pub use constants::READ_TOOL_NAME;
use constants::{DESCRIPTION, LIMIT_DESCRIPTION, LIMIT_FIELD, MAX_FILE_BYTES, OFFSET_DESCRIPTION, OFFSET_FIELD};
use image::{detect, image_outcome};
use render::{OffsetPastEnd, render_text_read};

/// How the tool declares line ranges and reports empty or out-of-range reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadPresentation {
    /// Preserve empty text and report invalid offsets as argument errors.
    Shared,
    /// Show Pi's empty output marker, report line counts on offset failure and attach BMP files as PNG images.
    Pi,
}

/// Reads a file in the workspace, from a line for some lines.
///
/// Text reads keep the head of the requested range and name the offset to
/// continue from. That shaping is independent of Bash tail truncation.
/// Images the host can deliver are attached beside a short note.
#[derive(Debug, Clone)]
pub struct ReadTool {
    spec: ToolSpec,
    presentation: ReadPresentation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReadInput {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

impl ReadTool {
    /// The tool. `shape` is accepted so composition roots can keep passing
    /// the style's output shape; reads do not apply Bash tail shaping.
    #[must_use]
    pub fn new(_shape: OutputShape) -> Self {
        Self::presented(ReadPresentation::Shared)
    }

    /// Selects the declaration and result wording independently of Bash output shaping.
    #[must_use]
    pub fn presented(presentation: ReadPresentation) -> Self {
        let properties = |range: fn(&str) -> Value| {
            vec![
                path_property(),
                (OFFSET_FIELD, range(OFFSET_DESCRIPTION)),
                (LIMIT_FIELD, range(LIMIT_DESCRIPTION)),
            ]
        };
        let input_schema = match presentation {
            ReadPresentation::Shared => object_schema(properties(line_count_property), &[PATH_FIELD]),
            ReadPresentation::Pi => open_object_schema(properties(number_property), &[PATH_FIELD]),
        };
        Self {
            presentation,
            spec: ToolSpec {
                name: ToolName::from_static(READ_TOOL_NAME),
                description: DESCRIPTION.to_owned(),
                input_schema,
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
        }
    }

    /// Selects the wording shown to the model.
    #[must_use]
    pub fn with_wording(mut self, wording: &crate::ToolWording<'_>) -> Self {
        wording.apply(&mut self.spec);
        self
    }
}

fn decode(arguments: &Value) -> Result<ReadInput, String> {
    let object = object(READ_TOOL_NAME, arguments)?;
    Ok(ReadInput {
        path: path(object)?,
        offset: optional_line_count(object, OFFSET_FIELD)?,
        limit: optional_line_count(object, LIMIT_FIELD)?,
    })
}

async fn read_capped(
    files: &dyn trogonai_harness_host::FileSystem,
    resolved: &std::path::Path,
    display: &str,
) -> Result<Vec<u8>, ToolError> {
    let metadata = files
        .metadata(resolved)
        .await
        .map_err(|error| fs_failure(display, &error))?;
    if !metadata.is_file {
        return Err(ToolError::Failed(format!("{display} is not a file")));
    }
    if metadata.len > MAX_FILE_BYTES {
        return Err(ToolError::Failed(format!(
            "{display} holds {} bytes, more than the {MAX_FILE_BYTES}-byte read limit",
            metadata.len
        )));
    }
    let limit = FileReadLimit::new(usize::try_from(MAX_FILE_BYTES).unwrap_or(usize::MAX).saturating_add(1));
    let bytes = files
        .read_prefix_bounded(resolved, limit)
        .await
        .map_err(|error| fs_failure(display, &error))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_FILE_BYTES {
        return Err(ToolError::Failed(format!(
            "{display} holds {} bytes, more than the {MAX_FILE_BYTES}-byte read limit",
            bytes.len()
        )));
    }
    Ok(bytes)
}

#[async_trait(?Send)]
impl Tool for ReadTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn validate(&self, arguments: &Value) -> Result<(), String> {
        decode(arguments).map(|_| ())
    }

    fn call_reads_only(&self, arguments: &Value) -> bool {
        decode(arguments).is_ok()
    }

    fn script_callable(&self) -> bool {
        true
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Read).labelled("Reading", "Read")
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        if context.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let input = decode(&arguments).map_err(ToolError::InvalidArguments)?;
        let resolved = workspace_path(context, &input.path)?;
        let files = context.host.files();
        let bytes = read_capped(files, &resolved, &input.path).await?;
        if let Some(kind) = detect(&bytes) {
            let (content, images) = image_outcome(&bytes, kind, self.presentation);
            return Ok(ToolOutcome::text(content).with_images(images));
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| ToolError::Failed(format!("{} is not UTF-8 text; look into it with bash", input.path)))?;
        match render_text_read(&text, &input.path, input.offset, input.limit) {
            Ok(rendered) if self.presentation == ReadPresentation::Pi && rendered.content.is_empty() => {
                Ok(ToolOutcome::text("(no tool output)"))
            }
            Ok(rendered) => Ok(ToolOutcome::text(rendered.content)),
            Err(OffsetPastEnd { offset, total }) => match self.presentation {
                ReadPresentation::Pi => Err(ToolError::Failed(format!(
                    "Offset {offset} is beyond end of file ({total} lines total)"
                ))),
                ReadPresentation::Shared => Err(ToolError::InvalidArguments(format!(
                    "`{OFFSET_FIELD}` {offset} is past the end of {}, which has {total} {}",
                    input.path,
                    if total == 1 { "line" } else { "lines" }
                ))),
            },
        }
    }
}

#[cfg(test)]
mod tests;
