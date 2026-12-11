//! A `write_file` for testing what the dispatcher does around a file effect.
//!
//! The shipped `write_file` is a component whose host stages the change, so it
//! never runs through `Dispatcher::run`. The claims these tests make are about
//! the dispatcher itself (approval, cancellation, the admitted scope), which a
//! file effect is the sharpest way to observe. This tool is the smallest one
//! with a real effect: it writes through the call's own host, under the call's
//! workspace root, and says which path it touched.

use async_trait::async_trait;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::{
    FileMutationTool, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::ToolName;

struct WorkspaceWrite {
    spec: ToolSpec,
}

#[async_trait(?Send)]
impl Tool for WorkspaceWrite {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn requires_approval(&self) -> bool {
        true
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let field = |name: &str| {
            arguments[name]
                .as_str()
                .ok_or_else(|| ToolError::Failed(format!("{name} is required")))
        };
        let root = context
            .primary_root()
            .ok_or_else(|| ToolError::Failed("no workspace".into()))?;
        let path = root.join(field("path")?);
        context
            .host
            .files()
            .write(&path, field("content")?.as_bytes())
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        Ok(ToolOutcome::text(format!("wrote {}", path.display())).touching(path))
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        Some(self)
    }
}

impl FileMutationTool for WorkspaceWrite {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        Ok(MutationInput::Write {
            path: arguments["path"]
                .as_str()
                .ok_or_else(|| ToolError::InvalidArguments("path is required".into()))?
                .to_owned(),
            content: arguments["content"]
                .as_str()
                .ok_or_else(|| ToolError::InvalidArguments("content is required".into()))?
                .to_owned(),
        })
    }
}

/// A registry holding only that `write_file`.
pub fn registry() -> Registry {
    Registry::new()
        .with(std::sync::Arc::new(WorkspaceWrite {
            spec: ToolSpec {
                name: ToolName::new("write_file").expect("a name a tool may have"),
                description: "Writes a file in the workspace.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "content": {"type": "string"}
                    },
                    "required": ["path", "content"]
                }),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::PathCreateParent,
                permission_category: None,
            },
        }))
        .expect("one tool cannot collide with itself")
}
