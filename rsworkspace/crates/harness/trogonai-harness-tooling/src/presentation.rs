//! Naming a call for the person watching it.

use trogonai_harness_contracts::CallPresentation;
use trogonai_harness_types::{ToolActivityKind, ToolCall, ToolName};

use crate::Registry;

/// What a line of rendered progress turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProgressLabelKind {
    /// No registered tool claims this text.
    #[default]
    None,
    /// A tool's running label.
    Started,
    /// A tool's completed label.
    Completed,
}

impl Registry {
    /// Whether a rendered progress line announces a call starting or finishing.
    ///
    /// Only the static labels are consulted, never a per-call override, so a tool that renames
    /// itself from its arguments classifies as [`ProgressLabelKind::None`].
    #[must_use]
    pub fn classify_progress_label(&self, text: &str) -> ProgressLabelKind {
        for tool in self.tools() {
            let presentation = tool.presentation();
            if starts_with_progress_label(text, &presentation.action_label) {
                return ProgressLabelKind::Started;
            }
            if starts_with_progress_label(text, &presentation.completed_action_label) {
                return ProgressLabelKind::Completed;
            }
        }
        ProgressLabelKind::None
    }

    /// What kind of work a tool of this name does.
    ///
    /// Unregistered MCP names retain their protocol activity kind; other
    /// unregistered names are commands supplied by another runtime.
    #[must_use]
    pub fn activity_kind(&self, name: &ToolName) -> ToolActivityKind {
        self.get(name).map_or_else(
            || unregistered_activity_kind(name),
            |tool| tool.presentation().activity_kind,
        )
    }

    /// How to describe one call, with its own arguments taken into account.
    ///
    /// [`None`] means the name is not registered. Arguments that are not a JSON
    /// object are the tool's static presentation rather than an error, because a
    /// call too malformed to run is still a call a surface has to name while it
    /// fails.
    #[must_use]
    pub fn presentation_for_call(&self, call: &ToolCall) -> Option<CallPresentation> {
        let tool = self.get(&call.name)?;
        let Ok(arguments @ serde_json::Value::Object(_)) =
            serde_json::from_str::<serde_json::Value>(&call.arguments_json)
        else {
            return Some(tool.presentation());
        };
        Some(tool.presentation_for(&arguments))
    }

    /// What kind of work one call is, with its own arguments taken into account.
    #[must_use]
    pub fn activity_kind_for_call(&self, call: &ToolCall) -> ToolActivityKind {
        self.presentation_for_call(call).map_or_else(
            || unregistered_activity_kind(&call.name),
            |presentation| presentation.activity_kind,
        )
    }
}

fn unregistered_activity_kind(name: &ToolName) -> ToolActivityKind {
    if name.as_str().starts_with("mcp_") {
        ToolActivityKind::Mcp
    } else {
        ToolActivityKind::Command
    }
}

/// Whether `text` opens with `label` as a whole word.
///
/// A label is a prefix only when the text ends there or continues with a space,
/// so `Running mock` does not claim `Running mockery`.
fn starts_with_progress_label(text: &str, label: &str) -> bool {
    text.strip_prefix(label)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

#[cfg(test)]
mod tests;
