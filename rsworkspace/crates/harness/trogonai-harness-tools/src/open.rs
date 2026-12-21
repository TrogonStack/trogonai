//! The tool that hands a path to whatever the person's machine opens it with.

use crate::tool_schema::shipped_name;
use async_trait::async_trait;

use trogonai_harness_contracts::{
    ObservedEntry, PermissionTarget, TargetEntries, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::LaunchOutcome;
use trogonai_harness_workspace::{PathScope, ResolveMode};

use crate::fs::{Fields, locate, refuse, shown, workspace};

/// Opens a file in whatever application the machine associates with it.
#[derive(Debug)]
pub struct OpenFileTool {
    spec: ToolSpec,
}

impl Default for OpenFileTool {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenFileTool {
    /// Builds the tool.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name("open_file"),
                // Shared with the desktop component, so either serves the same tool.
                description: trogonai_harness_tool_text::OPEN_FILE_DESCRIPTION.into(),
                input_schema: crate::fs::shared_schema(trogonai_harness_tool_text::OPEN_FILE_SCHEMA),
                // It still asks, because the change is to what the person is looking at.
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::PathExisting,
                permission_category: None,
            },
        }
    }
}

#[async_trait(?Send)]
impl Tool for OpenFileTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn target_entries(&self) -> TargetEntries {
        TargetEntries::Observed(ObservedEntry::Only)
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let requested = Fields::of("open_file", &arguments)?.required_string("path")?;
        let root = workspace(context)?;
        let target = locate(
            &requested,
            ResolveMode::Existing,
            PathScope::WorkspaceOrExternal,
            &root,
            context,
        )
        .await
        .map_err(refuse)?;

        let relative = shown(&target, &root);
        let absolute = target.as_path().display().to_string();
        match context.host.urls().launch(&absolute).await {
            LaunchOutcome::Opened => Ok(ToolOutcome::text(format!("opened {relative}"))),
            // The one failure that is about the machine rather than the file, and
            // the model is told so rather than being invited to try another path.
            LaunchOutcome::Unsupported => Err(ToolError::Failed("open_file not supported on this OS".to_owned())),
            // It names the resolved path here rather than the relative one, because a launcher
            // that refused refused that path.
            LaunchOutcome::Ended(_) | LaunchOutcome::NotLaunched => {
                Err(ToolError::Failed(format!("failed to open {absolute}")))
            }
        }
    }
}
