//! A `read` tool that returns lines of a text file in the workspace.

mod constants;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::{
    CallPresentation, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_types::{ToolActivityKind, ToolName};

use crate::file_tool::{
    fs_failure, line_count_property, object, object_schema, optional_line_count, path, path_property, workspace_path,
};
use crate::output_shape::OutputShape;

pub use constants::READ_TOOL_NAME;
use constants::{
    DESCRIPTION, EMPTY_FILE, LIMIT_DESCRIPTION, LIMIT_FIELD, MAX_FILE_BYTES, OFFSET_DESCRIPTION, OFFSET_FIELD,
};

/// Reads a text file in the workspace, from a line for some lines.
///
/// The lines read are shaped by the tool's [`OutputShape`], so a selection
/// too long to return whole keeps the part the shape keeps and says how much
/// it left out. A selection that stops before the end of the file is followed
/// by a note naming the offset to read on from.
#[derive(Debug, Clone)]
pub struct ReadTool {
    spec: ToolSpec,
    shape: OutputShape,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReadInput {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

impl ReadTool {
    /// The tool, shaping the lines it reads with `shape`.
    #[must_use]
    pub fn new(shape: OutputShape) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::from_static(READ_TOOL_NAME),
                description: DESCRIPTION.to_owned(),
                input_schema: object_schema(
                    vec![
                        path_property(),
                        (OFFSET_FIELD, line_count_property(OFFSET_DESCRIPTION)),
                        (LIMIT_FIELD, line_count_property(LIMIT_DESCRIPTION)),
                    ],
                    &[crate::file_tool::PATH_FIELD],
                ),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            shape,
        }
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

/// The lines of `text` the call asked for, shaped, or why there are none.
fn select(text: &str, input: &ReadInput, shape: OutputShape) -> Result<String, String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let total = lines.len();
    let first = input.offset.unwrap_or(1);
    if total == 0 && first == 1 {
        return Ok(EMPTY_FILE.to_owned());
    }
    if first > total {
        return Err(format!(
            "`{OFFSET_FIELD}` {first} is past the end of {}, which has {total} {}",
            input.path,
            if total == 1 { "line" } else { "lines" }
        ));
    }
    let end = input
        .limit
        .map_or(total, |limit| first.saturating_sub(1).saturating_add(limit).min(total));
    let selected = lines.get(first.saturating_sub(1)..end).unwrap_or_default().concat();
    let mut content = shape.apply(&selected);
    if end < total {
        if !content.ends_with('\n') {
            content.push('\n');
        }
        let left = total - end;
        content.push_str(&format!(
            "[{left} more {} in the file; read on with {OFFSET_FIELD} {}]",
            if left == 1 { "line" } else { "lines" },
            end + 1
        ));
    }
    Ok(content)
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

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Read).labelled("Reading", "Read")
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode(&arguments).map_err(ToolError::InvalidArguments)?;
        let resolved = workspace_path(context, &input.path)?;
        let files = context.host.files();
        let metadata = files
            .metadata(&resolved)
            .await
            .map_err(|error| fs_failure(&input.path, &error))?;
        if !metadata.is_file {
            return Err(ToolError::Failed(format!("{} is not a file", input.path)));
        }
        if metadata.len > MAX_FILE_BYTES {
            return Err(ToolError::Failed(format!(
                "{} holds {} bytes, more than the {MAX_FILE_BYTES} read reads; look into it with bash",
                input.path, metadata.len
            )));
        }
        let bytes = files
            .read(&resolved)
            .await
            .map_err(|error| fs_failure(&input.path, &error))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| ToolError::Failed(format!("{} is not UTF-8 text; look into it with bash", input.path)))?;
        select(&text, &input, self.shape)
            .map(ToolOutcome::text)
            .map_err(ToolError::InvalidArguments)
    }
}

#[cfg(test)]
mod tests;
