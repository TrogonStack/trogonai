//! The browser build's completion-only `shell` tool.

use crate::tool_schema::shipped_name;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::schema::{Fields, JsonType, ObjectSchema, Property, PropertyValue};
use trogonai_harness_contracts::{
    CallPresentation, CapturedCommandHost, LabelArgKind, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome,
    ToolRisk, ToolSpec,
};
use trogonai_harness_terminal::limits::MAX_COMMAND_BYTES;
use trogonai_harness_terminal::text::CommandText;
use trogonai_harness_tooling::command_admission::{
    AdmissionFingerprint, CommandExecutionAuthority, CommandExecutionMode,
};
use trogonai_harness_types::ToolActivityKind;

use crate::fs;
use crate::terminal::{CapturedCommand, CapturedCommands};

mod constants;
pub use constants::DESCRIPTION;

/// Why a call was not a command this workspace can run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NotAWorkspaceCommandError {
    /// The arguments were not an object.
    #[error("browser shell arguments must be an object")]
    NotAnObject,
    /// No action was named.
    #[error("browser shell requires string field action")]
    NoAction,
    /// An action was named that this workspace does not have.
    #[error("browser shell action must be run")]
    NotRun,
    /// No command was given.
    #[error("browser shell requires string field command")]
    NoCommand,
    /// The command was not text.
    #[error("browser shell field command must be a string")]
    CommandNotText,
    /// Something was sent that this workspace has nowhere to put.
    #[error("browser shell accepts only action and command")]
    OtherFields,
    /// The command was longer than the workspace accepts.
    #[error("browser shell field command exceeds 65536 bytes")]
    CommandTooLong,
}

/// The name [`NotAWorkspaceCommandError`] had before every error type ended in `Error`.
pub type NotAWorkspaceCommand = NotAWorkspaceCommandError;

/// The command a call is asking to run, if it is asking for one this workspace
/// can run.
pub fn gate(arguments: &Value) -> Result<&str, NotAWorkspaceCommandError> {
    let object = arguments.as_object().ok_or(NotAWorkspaceCommandError::NotAnObject)?;
    let action = object
        .get("action")
        .ok_or(NotAWorkspaceCommandError::NoAction)?
        .as_str()
        .ok_or(NotAWorkspaceCommandError::NotRun)?;
    if action != "run" {
        return Err(NotAWorkspaceCommandError::NotRun);
    }
    let command = object
        .get("command")
        .ok_or(NotAWorkspaceCommandError::NoCommand)?
        .as_str()
        .ok_or(NotAWorkspaceCommandError::CommandNotText)?;
    if object.len() != 2 {
        return Err(NotAWorkspaceCommandError::OtherFields);
    }
    if command.len() > MAX_COMMAND_BYTES {
        return Err(NotAWorkspaceCommandError::CommandTooLong);
    }
    Ok(command)
}

fn input_schema() -> ObjectSchema {
    let action = Property::new("action", PropertyValue::one_of(JsonType::String, ["run"]));
    let command = Property {
        max_length: Some(MAX_COMMAND_BYTES),
        ..Property::new("command", PropertyValue::of(JsonType::String))
            .described("Foreground command to run in the browser workspace.")
    };
    ObjectSchema::Fields(Fields {
        required: vec!["action".to_owned(), "command".to_owned()],
        properties: vec![action, command],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

/// The browser workspace's completion-only shell.
pub struct BrowserWorkspaceShell {
    spec: ToolSpec,
    commands: Arc<dyn CapturedCommands>,
    admission: Option<AdmissionFingerprint>,
}

impl std::fmt::Debug for BrowserWorkspaceShell {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BrowserWorkspaceShell")
            .field("spec", &self.spec)
            .finish_non_exhaustive()
    }
}

impl BrowserWorkspaceShell {
    /// The tool, over whatever runs commands in this workspace.
    ///
    /// # Panics
    ///
    /// Never: `shell` is a name a tool may be called.
    #[must_use]
    pub fn new(commands: Arc<dyn CapturedCommands>) -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name(trogonai_harness_types::command_tool::SHELL_TOOL_NAME),
                description: DESCRIPTION.to_owned(),
                input_schema: input_schema().to_json(),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::CommandCwd,
                permission_category: None,
            },
            commands,
            admission: None,
        }
    }
}

#[async_trait(?Send)]
impl Tool for BrowserWorkspaceShell {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Command)
            .labelled("Using shell", "Used shell")
            .naming(LabelArgKind::Action, "session")
    }

    fn with_execution_authority(&self, authority: &dyn std::any::Any) -> Option<Arc<dyn Tool>> {
        let CommandExecutionAuthority::ShellAllowed { fingerprint, .. } = authority.downcast_ref()? else {
            return None;
        };
        let request = fingerprint.context();
        if request.environment != trogonai_harness_contracts::CommandEnvironment::WorkspaceClean
            || request.background
            || request.execution_mode != CommandExecutionMode::Captured
        {
            return None;
        }
        Some(Arc::new(Self {
            admission: Some(fingerprint.clone()),
            ..Self::new(self.commands.clone())
        }))
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn uses_command_authority(&self, arguments: &serde_json::Value) -> bool {
        let _ = arguments;
        true
    }

    fn captured_command_host(&self) -> CapturedCommandHost {
        CapturedCommandHost::WorkspaceClean
    }

    fn validate(&self, arguments: &Value) -> Result<(), String> {
        let command = gate(arguments).map_err(|error| error.to_string())?;
        CommandText::new(command)
            .map(|_| ())
            .map_err(|_| "shell run arguments are invalid: InvalidCommand".to_owned())
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let command = gate(&arguments).map_err(|error| ToolError::Failed(error.to_string()))?;
        let command = CommandText::new(command)
            .map_err(|_| ToolError::Failed("shell run arguments are invalid: InvalidCommand".to_owned()))?;
        let root = fs::workspace(context)?;
        if !self.admission.as_ref().is_some_and(|admission| {
            let request = admission.context();
            request.command == command.as_str() && std::path::Path::new(&request.resolved_cwd) == root.as_path()
        }) {
            return Err(ToolError::Denied(
                "shell requires approval for this command and workspace".to_owned(),
            ));
        }
        self.commands
            .execute(CapturedCommand {
                command,
                cwd: root.as_path().to_path_buf(),
                profile: None,
            })
            .await
    }
}

#[cfg(test)]
mod tests;
