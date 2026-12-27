//! A `write` tool that writes a whole text file in the workspace.

mod constants;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::{
    CallPresentation, FileChangeKind, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::FsError;
use trogonai_harness_types::{ToolActivityKind, ToolName};

use crate::file_tool::{
    PATH_FIELD, fs_failure, object, object_schema, open_object_schema, path, path_property, string, string_property,
    workspace_path,
};

pub use constants::WRITE_TOOL_NAME;
use constants::{CONTENT_DESCRIPTION, CONTENT_FIELD, DESCRIPTION};

/// The argument schema offered for writing a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WritePresentation {
    /// Advertise only the named arguments.
    Shared,
    /// Leave the policy for additional keys unspecified.
    Pi,
}

/// Writes `content` as the whole of a file in the workspace, creating the
/// file and its directories when they do not exist and replacing it when it
/// does.
#[derive(Debug, Clone)]
pub struct WriteTool {
    spec: ToolSpec,
    receipt: fn(&str, usize) -> String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WriteInput {
    path: String,
    content: String,
}

impl WriteTool {
    /// The tool with the original shared declaration.
    #[must_use]
    pub fn new() -> Self {
        Self::presented(WritePresentation::Shared)
    }

    /// Choose a declaration independently of the success message.
    #[must_use]
    pub fn presented(presentation: WritePresentation) -> Self {
        let schema = match presentation {
            WritePresentation::Shared => object_schema,
            WritePresentation::Pi => open_object_schema,
        };
        Self {
            receipt: |path, bytes| format!("Wrote {bytes} bytes to {path}."),
            spec: ToolSpec {
                name: ToolName::from_static(WRITE_TOOL_NAME),
                description: DESCRIPTION.to_owned(),
                input_schema: schema(
                    vec![path_property(), (CONTENT_FIELD, string_property(CONTENT_DESCRIPTION))],
                    &[PATH_FIELD, CONTENT_FIELD],
                ),
                risk: ToolRisk::Reversible,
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

    /// Selects the success message using the requested path and the byte count.
    /// The tool still resolves and records the same touched path.
    #[must_use]
    pub fn with_receipt(mut self, receipt: fn(&str, usize) -> String) -> Self {
        self.receipt = receipt;
        self
    }
}

impl Default for WriteTool {
    fn default() -> Self {
        Self::new()
    }
}

fn decode(arguments: &Value) -> Result<WriteInput, String> {
    let object = object(WRITE_TOOL_NAME, arguments)?;
    Ok(WriteInput {
        path: path(object)?,
        content: string(object, CONTENT_FIELD)?,
    })
}

#[async_trait(?Send)]
impl Tool for WriteTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn validate(&self, arguments: &Value) -> Result<(), String> {
        decode(arguments).map(|_| ())
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn script_callable(&self) -> bool {
        true
    }

    fn declared_file_change(&self) -> Option<FileChangeKind> {
        Some(FileChangeKind::Write)
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Edit).labelled("Writing", "Wrote")
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode(&arguments).map_err(ToolError::InvalidArguments)?;
        let resolved = workspace_path(context, &input.path)?;
        let files = context.host.files();
        match files.metadata(&resolved).await {
            Ok(metadata) if metadata.is_dir => {
                return Err(ToolError::Failed(format!("{} is a directory, not a file", input.path)));
            }
            Ok(_) | Err(FsError::NotFound(_)) => {}
            Err(error) => return Err(fs_failure(&input.path, &error)),
        }
        if let Some(parent) = resolved.parent() {
            files
                .create_dir_all(parent)
                .await
                .map_err(|error| fs_failure(&input.path, &error))?;
        }
        files
            .write(&resolved, input.content.as_bytes())
            .await
            .map_err(|error| fs_failure(&input.path, &error))?;
        Ok(ToolOutcome::text((self.receipt)(&input.path, input.content.len())).touching(resolved))
    }
}

#[cfg(test)]
mod tests;
