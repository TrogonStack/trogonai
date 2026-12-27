//! An `edit` tool that replaces text in a workspace file.

mod apply;
mod constants;
mod input;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::{
    CallPresentation, FileChangeKind, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_types::{ToolActivityKind, ToolName};

use crate::file_tool::{
    PATH_FIELD, fs_failure, object, object_schema, path, path_property, string, string_property, workspace_path,
};

pub use apply::{EditReplacement, apply_edits};
pub use constants::EDIT_TOOL_NAME;
use constants::{
    DESCRIPTION, NEW_TEXT_DESCRIPTION, NEW_TEXT_FIELD, OLD_TEXT_DESCRIPTION, OLD_TEXT_FIELD, PI_DESCRIPTION,
};
use input::{decode_pi, pi_schema};

/// How an `edit` call is advertised, decoded and reported.
///
/// Presentation owns the public schema, argument decoding and result text.
/// Path checks, the workspace root and the write itself stay on the tool, and
/// both presentations keep the same operation identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditPresentation {
    /// The original shared schema: one replacement named `old_text` and
    /// `new_text`, matched exactly.
    Shared,
    /// Pi: a list of replacements named `edits`, each matched against the
    /// original file, with some non-exact matches accepted.
    Pi,
}

/// Replaces text in a text file in the workspace.
///
/// [`EditPresentation::Shared`] replaces one exact `old_text` with
/// `new_text`. `old_text` must appear in exactly one place, counting places
/// that overlap, so the edit lands where the model meant it to. Nothing is
/// written when it appears nowhere or in more than one place.
///
/// [`EditPresentation::Pi`] takes a list of replacements and matches every
/// one against the same original contents before writing once.
#[derive(Debug, Clone)]
pub struct EditTool {
    spec: ToolSpec,
    presentation: EditPresentation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditInput {
    path: String,
    old_text: String,
    new_text: String,
}

impl EditTool {
    /// The tool, keeping the original shared schema so existing callers
    /// still offer one exact replacement per call.
    #[must_use]
    pub fn new() -> Self {
        Self::presented(EditPresentation::Shared)
    }

    /// The tool, advertising and decoding `presentation`.
    #[must_use]
    pub fn presented(presentation: EditPresentation) -> Self {
        let (description, input_schema) = match presentation {
            EditPresentation::Shared => (
                DESCRIPTION,
                object_schema(
                    vec![
                        path_property(),
                        (OLD_TEXT_FIELD, string_property(OLD_TEXT_DESCRIPTION)),
                        (NEW_TEXT_FIELD, string_property(NEW_TEXT_DESCRIPTION)),
                    ],
                    &[PATH_FIELD, OLD_TEXT_FIELD, NEW_TEXT_FIELD],
                ),
            ),
            EditPresentation::Pi => (PI_DESCRIPTION, pi_schema()),
        };
        Self {
            spec: ToolSpec {
                name: ToolName::from_static(EDIT_TOOL_NAME),
                description: description.to_owned(),
                input_schema,
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            presentation,
        }
    }

    /// Selects the wording shown to the model.
    #[must_use]
    pub fn with_wording(mut self, wording: &crate::ToolWording<'_>) -> Self {
        wording.apply(&mut self.spec);
        self
    }

    /// How this tool advertises, decodes and reports a call.
    #[must_use]
    pub const fn edit_presentation(&self) -> EditPresentation {
        self.presentation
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

async fn read_text(
    files: &dyn trogonai_harness_host::FileSystem,
    resolved: &std::path::Path,
    path: &str,
) -> Result<String, ToolError> {
    let bytes = files.read(resolved).await.map_err(|error| fs_failure(path, &error))?;
    String::from_utf8(bytes).map_err(|_| ToolError::Failed(format!("{path} is not UTF-8 text; change it with bash")))
}

#[async_trait(?Send)]
impl Tool for EditTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn replay_arguments(&self, arguments: &str) -> Option<String> {
        match self.presentation {
            EditPresentation::Pi => input::replay_pi(arguments),
            EditPresentation::Shared => None,
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), String> {
        match self.presentation {
            EditPresentation::Shared => decode(arguments).map(|_| ()),
            EditPresentation::Pi => decode_pi(arguments).map(|_| ()),
        }
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn script_callable(&self) -> bool {
        true
    }

    fn declared_file_change(&self) -> Option<FileChangeKind> {
        Some(FileChangeKind::Edit)
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Edit).labelled("Editing", "Edited")
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        match self.presentation {
            EditPresentation::Shared => self.call_shared(arguments, context).await,
            EditPresentation::Pi => self.call_pi(arguments, context).await,
        }
    }
}

impl EditTool {
    async fn call_shared(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode(&arguments).map_err(ToolError::InvalidArguments)?;
        let resolved = workspace_path(context, &input.path)?;
        let files = context.host.files();
        let text = read_text(files, &resolved, &input.path).await?;
        let edited = replace_once(&text, &input).map_err(ToolError::Failed)?;
        files
            .write(&resolved, edited.as_bytes())
            .await
            .map_err(|error| fs_failure(&input.path, &error))?;
        Ok(ToolOutcome::text(format!("Replaced one place in {}.", input.path)).touching(resolved))
    }

    async fn call_pi(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let (path, edits) = decode_pi(&arguments).map_err(ToolError::InvalidArguments)?;
        let resolved = workspace_path(context, &path)?;
        let files = context.host.files();
        let text = read_text(files, &resolved, &path).await?;
        let edited = apply_edits(&text, &path, &edits).map_err(ToolError::Failed)?;
        files
            .write(&resolved, edited.as_bytes())
            .await
            .map_err(|error| fs_failure(&path, &error))?;
        Ok(ToolOutcome::text(format!("Successfully replaced {} block(s) in {path}.", edits.len())).touching(resolved))
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod pi_tests;
