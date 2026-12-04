//! How one `shell` call is shown and classified before it runs.

use std::borrow::Cow;

use serde_json::Value;
use trogonai_harness_contracts::{CallPresentation, LabelArgKind};
use trogonai_harness_types::ToolActivityKind;

use super::fields::infer_action;
use super::input::{Action, Input};

/// Whether a run is executed as a captured command rather than through a tty.
#[must_use]
pub fn is_captured_command(input: &Input) -> bool {
    input.action == Action::Run && !input.tty
}

/// Whether the call stays on the process that serves the session.
#[must_use]
pub fn is_process_local(input: &Input) -> bool {
    match input.action {
        Action::Run => !input.tty,
        Action::Interact => input.chars.as_deref().is_none_or(str::is_empty),
        Action::Stop => true,
    }
}

/// Whether the call only observes and does not send input.
#[must_use]
pub fn reads_only(input: &Input) -> bool {
    match input.action {
        Action::Interact => input.chars.as_deref().is_none_or(str::is_empty),
        Action::Run | Action::Stop => false,
    }
}

/// How one call should read in the UI, when the arguments name an action.
#[must_use]
pub fn presentation(arguments: &Value) -> Option<CallPresentation> {
    let object = arguments.as_object()?;
    let action = match object.get("action") {
        Some(named) => named.as_str().and_then(Action::parse)?,
        None => infer_action(object)?,
    };
    Some(match action {
        Action::Run => CallPresentation::new(ToolActivityKind::Command)
            .labelled("Running", "Ran")
            .naming(LabelArgKind::Command, "command"),
        Action::Interact => {
            let chars = arguments.get("chars").and_then(Value::as_str);
            if chars.is_some_and(|text| !text.is_empty()) {
                session_presentation("Sending input to", "Sent input to")
            } else {
                session_presentation("Waiting for", "Observed")
            }
        }
        Action::Stop => session_presentation("Stopping", "Stopped"),
    })
}

fn session_presentation(action_label: &'static str, completed_label: &'static str) -> CallPresentation {
    CallPresentation {
        activity_kind: ToolActivityKind::Command,
        action_label: Cow::Borrowed(action_label),
        completed_action_label: Cow::Borrowed(completed_label),
        label_arg_kind: LabelArgKind::SessionId,
        label_arg_default: Cow::Borrowed("shell execution"),
    }
}

#[cfg(test)]
mod tests;
