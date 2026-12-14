//! An `edit` tool that replaces one exact piece of text in a workspace file.

mod constants;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::{
    CallPresentation, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_types::{ToolActivityKind, ToolName};

use crate::file_tool::{
    PATH_FIELD, fs_failure, object, object_schema, path, path_property, string, string_property, workspace_path,
};

pub use constants::EDIT_TOOL_NAME;
use constants::{DESCRIPTION, NEW_TEXT_DESCRIPTION, NEW_TEXT_FIELD, OLD_TEXT_DESCRIPTION, OLD_TEXT_FIELD};

/// Replaces `old_text` with `new_text` in a text file in the workspace.
///
/// `old_text` must appear in exactly one place, counting places that overlap,
/// so the edit lands where the model meant it to. Nothing is written when it
/// appears nowhere or in more than one place.
#[derive(Debug, Clone)]
pub struct EditTool {
    spec: ToolSpec,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditInput {
    path: String,
    old_text: String,
    new_text: String,
}

impl EditTool {
    /// The tool.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::from_static(EDIT_TOOL_NAME),
                description: DESCRIPTION.to_owned(),
                input_schema: object_schema(
                    vec![
                        path_property(),
                        (OLD_TEXT_FIELD, string_property(OLD_TEXT_DESCRIPTION)),
                        (NEW_TEXT_FIELD, string_property(NEW_TEXT_DESCRIPTION)),
                    ],
                    &[PATH_FIELD, OLD_TEXT_FIELD, NEW_TEXT_FIELD],
                ),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
        }
    }
}

impl Default for EditTool {
    fn default() -> Self {
        Self::new()
    }
}

fn decode(arguments: &Value) -> Result<EditInput, String> {
    let object = object(EDIT_TOOL_NAME, arguments)?;
    let input = EditInput {
        path: path(object)?,
        old_text: string(object, OLD_TEXT_FIELD)?,
        new_text: string(object, NEW_TEXT_FIELD)?,
    };
    if input.old_text.is_empty() {
        return Err(format!("`{OLD_TEXT_FIELD}` must not be empty"));
    }
    if input.old_text == input.new_text {
        return Err(format!("`{NEW_TEXT_FIELD}` is the same as `{OLD_TEXT_FIELD}`"));
    }
    Ok(input)
}

/// `text` with its one place matching `old` replaced by `new`, or why the
/// edit cannot tell where it goes.
fn replace_once(text: &str, input: &EditInput) -> Result<String, String> {
    let old = input.old_text.as_str();
    let Some(start) = text.find(old) else {
        return Err(format!("`{OLD_TEXT_FIELD}` was not found in {}", input.path));
    };
    let after_start = start + text[start..].chars().next().map_or(1, char::len_utf8);
    if text.get(after_start..).is_some_and(|rest| rest.contains(old)) {
        return Err(format!(
            "`{OLD_TEXT_FIELD}` matches more than one place in {}; include more of the text around it so it matches one",
            input.path
        ));
    }
    let before = text.get(..start).unwrap_or_default();
    let after = text.get(start + old.len()..).unwrap_or_default();
    Ok(format!("{before}{}{after}", input.new_text))
}

#[async_trait(?Send)]
impl Tool for EditTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn validate(&self, arguments: &Value) -> Result<(), String> {
        decode(arguments).map(|_| ())
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Edit).labelled("Editing", "Edited")
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode(&arguments).map_err(ToolError::InvalidArguments)?;
        let resolved = workspace_path(context, &input.path)?;
        let files = context.host.files();
        let bytes = files
            .read(&resolved)
            .await
            .map_err(|error| fs_failure(&input.path, &error))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| ToolError::Failed(format!("{} is not UTF-8 text; change it with bash", input.path)))?;
        let edited = replace_once(&text, &input).map_err(ToolError::Failed)?;
        files
            .write(&resolved, edited.as_bytes())
            .await
            .map_err(|error| fs_failure(&input.path, &error))?;
        Ok(ToolOutcome::text(format!("Replaced one place in {}.", input.path)).touching(resolved))
    }
}

#[cfg(test)]
mod tests;
