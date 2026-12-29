//! How the terminal names the host's tools while they run.

use trogonai_harness_agent::tool_contracts::{ToolExecutionResult, ToolFailureKind};
use trogonai_harness_agent::tool_presentation::ToolActionDescriber;
use trogonai_harness_contracts::{CallPresentation, LabelArgKind, PermissionTarget};
use trogonai_harness_core::app_agent_runtime::AppAgentRuntime;
use trogonai_harness_tooling::Registry;
use trogonai_harness_tooling::host_tool_runtime::HostFileMutation;
use trogonai_harness_types::{ToolActivityKind, ToolCall, ToolName};

use crate::rendering::feedback::line;

mod constants;
use constants::{MAX_LABEL_BYTES, PREPARING, PREPARING_COMMAND};

/// What a host tool is called, from the change or command it declares.
#[derive(Clone, Copy)]
pub(super) struct HostPresentation {
    kind: ToolActivityKind,
    running: &'static str,
    completed: &'static str,
    argument: LabelArgKind,
    fallback: &'static str,
    /// Whether its row opens before anyone has allowed it.
    opens_early: bool,
}

impl HostPresentation {
    pub(super) fn of(target: PermissionTarget, mutation: Option<HostFileMutation>) -> Self {
        let (kind, running, completed, argument, fallback) = match mutation {
            Some(HostFileMutation::Write) => (
                ToolActivityKind::Write,
                "Writing",
                "Wrote",
                LabelArgKind::Path,
                "a file",
            ),
            Some(HostFileMutation::Edit) => (
                ToolActivityKind::Edit,
                "Editing",
                "Edited",
                LabelArgKind::Path,
                "a file",
            ),
            Some(HostFileMutation::CreateDirectory) => (
                ToolActivityKind::Write,
                "Creating",
                "Created",
                LabelArgKind::Path,
                "a folder",
            ),
            Some(HostFileMutation::Remove) => (
                ToolActivityKind::Write,
                "Deleting",
                "Deleted",
                LabelArgKind::Path,
                "a file",
            ),
            Some(HostFileMutation::Rename) => (
                ToolActivityKind::Write,
                "Renaming",
                "Renamed",
                LabelArgKind::OldPath,
                "a file",
            ),
            Some(HostFileMutation::Copy) => (
                ToolActivityKind::Write,
                "Copying",
                "Copied",
                LabelArgKind::Source,
                "a file",
            ),
            None if target == PermissionTarget::CommandCwd => (
                ToolActivityKind::Command,
                "Running",
                "Ran",
                LabelArgKind::Command,
                "command",
            ),
            None => (
                ToolActivityKind::Read,
                CallPresentation::DEFAULT_ACTION_LABEL,
                CallPresentation::DEFAULT_COMPLETED_ACTION_LABEL,
                LabelArgKind::None,
                "",
            ),
        };
        Self {
            kind,
            running,
            completed,
            argument,
            fallback,
            opens_early: opens_early(kind, mutation.is_some_and(HostFileMutation::stages_content)),
        }
    }

    pub(super) fn presentation(self) -> CallPresentation {
        let opening = match (self.opens_early, self.kind) {
            (true, ToolActivityKind::Command) => PREPARING_COMMAND,
            (true, _) => PREPARING,
            (false, _) => self.running,
        };
        CallPresentation::new(self.kind)
            .labelled(opening, self.completed)
            .naming(self.argument, self.fallback)
    }

    /// The presentation of one call, naming it by a bounded, masked argument.
    pub(super) fn presentation_for(self, arguments: &serde_json::Value) -> CallPresentation {
        let presentation = self.presentation();
        match presentation.label_value(arguments) {
            Some(value) => {
                let shown = line(value, MAX_LABEL_BYTES);
                presentation.naming(LabelArgKind::None, shown)
            }
            None => presentation,
        }
    }
}

fn opens_early(kind: ToolActivityKind, staged: bool) -> bool {
    !staged
        && matches!(
            kind,
            ToolActivityKind::Command | ToolActivityKind::Write | ToolActivityKind::Edit
        )
}

/// The line a row that opened early shows once its call is allowed to run.
pub(super) fn started_line(
    registry: &Registry,
    definition: &crate::wit_tool::Definition,
    call: &ToolCall,
) -> Option<String> {
    let tool = registry.get(&call.name)?;
    let target = tool.spec().permission_target;
    let mutation = definition.file_mutation.map(super::host_mutation);
    let presentation = HostPresentation::of(target, mutation);
    if !presentation.opens_early {
        return None;
    }
    let describer = AppAgentRuntime::new(registry, "", None);
    Some(describer.describe_denied(call, None, presentation.running, &[]))
}

/// Whether a command's result is output of a command that ran.
pub(super) fn produced_command_output(execution: &ToolExecutionResult) -> bool {
    !execution.cancelled
        && !execution.was_denied()
        && !matches!(
            execution.failure_kind,
            ToolFailureKind::Denied | ToolFailureKind::Preflight
        )
}

/// Describes rows as the native application does, naming a staged change by
/// its own path when the runtime resolved none.
pub(super) struct Describer<'a> {
    inner: AppAgentRuntime<'a>,
    registry: &'a Registry,
}

impl<'a> Describer<'a> {
    pub(super) fn new(registry: &'a Registry, workspace_root: &'a str) -> Self {
        Self {
            inner: AppAgentRuntime::new(registry, workspace_root, None),
            registry,
        }
    }

    fn path(&self, call: &ToolCall, shown: Option<&str>) -> Option<String> {
        if shown.is_some() || !self.registry.declares_file_mutation(&call.name) {
            return None;
        }
        let arguments: serde_json::Value = serde_json::from_str(&call.arguments_json).ok()?;
        let path = arguments.get("path")?.as_str()?;
        Some(line(path, MAX_LABEL_BYTES))
    }
}

impl ToolActionDescriber for Describer<'_> {
    fn describe(&self, call: &ToolCall, shown: Option<&str>, advertised: &[ToolName]) -> String {
        let path = self.path(call, shown);
        self.inner.describe(call, shown.or(path.as_deref()), advertised)
    }

    fn describe_completed(&self, call: &ToolCall, shown: Option<&str>, advertised: &[ToolName]) -> String {
        let path = self.path(call, shown);
        self.inner
            .describe_completed(call, shown.or(path.as_deref()), advertised)
    }

    fn describe_denied(&self, call: &ToolCall, shown: Option<&str>, label: &str, advertised: &[ToolName]) -> String {
        let path = self.path(call, shown);
        self.inner
            .describe_denied(call, shown.or(path.as_deref()), label, advertised)
    }
}

#[cfg(test)]
mod tests;
