//! What to do when a call cannot be reduced to a target at all.
//!
//! A call whose path is not there still has to be judged before the tool may
//! say so, because "no such file" is a report about the workspace and handing
//! one to a model that was never allowed to look answers a question nobody
//! permitted. So a failure to resolve is not a refusal by itself: it walks down
//! a ladder, from the entry, to where the entry would be, to what was asked for.

use trogonai_harness_contracts::{PermissionTarget, ToolContext, ToolSpec};
use trogonai_harness_host::FsError;
use trogonai_harness_permissions::target::{
    CallTarget, TargetError, TargetResolver, WorkspaceTargets, reaches_outside_the_workspace,
};
use trogonai_harness_types::{ToolCall, ToolName};
use trogonai_harness_workspace::ResolveError;

mod constants;
use constants::{SEARCH_TOOL, TWO_PATH_TOOLS};

/// Whether this failure refuses the call outright.
///
/// Everything else is left to the ordinary path, where the tool gets to explain itself.
#[must_use]
pub fn resolution_refuses_call(tool: &ToolName, error: &TargetError) -> bool {
    tool.as_str() == SEARCH_TOOL && matches!(error, TargetError::Resolve(ResolveError::PathOutsideWorkspace(_)))
}

/// What the model is told about a failure to resolve, when it is told anything.
///
/// The message names the exact argument the model can correct. File tools
/// prefer `path`; command tools prefer `cwd`, so an unrelated extra key cannot
/// misidentify the target that failed.
#[must_use]
pub fn resolution_failure_message(call: &ToolCall, error: &TargetError) -> Option<String> {
    // These are the arguments themselves, and saying so is what lets the model fix them.
    if matches!(
        error,
        TargetError::NotAnObject | TargetError::MissingArgument { .. } | TargetError::Domain(_)
    ) {
        return Some(error.to_string());
    }
    let (reason, error_name) = resolution_failure_description(error)?;
    let path = target_path_for_failure_message(call);
    match (reason, path) {
        (Some(reason), Some(path)) => Some(format!("{reason}: {path}")),
        (Some(reason), None) => Some(reason.to_owned()),
        (None, Some(path)) => Some(format!("Cannot resolve path \"{path}\": {error_name}")),
        (None, None) => Some(format!("Cannot resolve tool target path: {error_name}")),
    }
}

/// Whether a failure to find the entry may be answered further down the ladder.
///
/// `NotDir` and `AccessDenied` collapse into the host errors that carry the same news: some
/// component of the path is not a directory, or the host would not say.
#[must_use]
pub fn recoverable_existing_path_failure(error: &TargetError) -> bool {
    matches!(
        error,
        TargetError::Resolve(ResolveError::Fs(
            FsError::NotFound(_) | FsError::WrongKind(_) | FsError::PermissionDenied(_)
        ))
    )
}

/// The target a live authority check is made against, missing entry or not.
///
/// Three rungs: the entry as it is, where the entry would be, and what the call asked for. Each
/// is only tried when the one above failed for a reason the next one can answer, so a call
/// refused for reaching outside the workspace is never quietly retried into a target it was not
/// allowed to name.
///
/// # Errors
///
/// Returns the failure of whichever rung the ladder stopped on.
pub async fn live_authority_target(
    targets: &WorkspaceTargets,
    spec: &ToolSpec,
    arguments: &serde_json::Value,
    context: &ToolContext,
) -> Result<CallTarget, TargetError> {
    let resolved = targets.resolve(spec, arguments, context).await;
    let Err(error) = resolved else {
        return resolved;
    };
    if !recoverable_existing_path_failure(&error) || !names_one_existing_path(spec) {
        return Err(error);
    }
    match targets.missing_path_target(spec, arguments, context).await {
        Ok(target) => Ok(target),
        Err(fallback) if recoverable_existing_path_failure(&fallback) => {
            targets.unresolved_path_target(spec, arguments, context)
        }
        Err(fallback) => Err(fallback),
    }
}

/// Whether the call names exactly one path that was supposed to be there.
///
/// A move or a copy names two, so a single missing one says nothing about which
/// of them the rules should be asked about.
fn names_one_existing_path(spec: &ToolSpec) -> bool {
    spec.permission_target == PermissionTarget::PathExisting && !TWO_PATH_TOOLS.contains(&spec.name.as_str())
}

/// The actionable summary and stable diagnostic name for a resolution failure.
fn resolution_failure_description(error: &TargetError) -> Option<(Option<&'static str>, &'static str)> {
    match error {
        TargetError::Resolve(ResolveError::Fs(FsError::NotFound(_))) => Some((Some("Path not found"), "FileNotFound")),
        TargetError::Resolve(ResolveError::Fs(FsError::WrongKind(_))) => {
            Some((Some("Path is not a directory"), "NotDir"))
        }
        TargetError::Resolve(ResolveError::Fs(FsError::PermissionDenied(_))) => {
            Some((Some("Access denied for path"), "PermissionDenied"))
        }
        TargetError::Resolve(ResolveError::PathOutsideWorkspace(_)) => {
            Some((Some("Path is outside the workspace"), "PathOutsideWorkspace"))
        }
        TargetError::Resolve(ResolveError::HomeNotSet) => Some((None, "HomeNotSet")),
        TargetError::Resolve(ResolveError::InvalidPath { .. } | ResolveError::Empty) => Some((None, "InvalidPath")),
        TargetError::Resolve(ResolveError::Fs(FsError::Other { .. })) => Some((None, "InputOutput")),
        TargetError::NoWorkspace(_) | TargetError::Workspace(_) => Some((None, "WorkspaceUnavailable")),
        _ => None,
    }
}

/// Best-effort extraction of the path argument that failed.
fn target_path_for_failure_message(call: &ToolCall) -> Option<String> {
    let arguments = serde_json::from_str::<serde_json::Value>(&call.arguments_json).ok()?;
    let arguments = arguments.as_object()?;
    let file_tool = reaches_outside_the_workspace(call.name.as_str());
    let (primary, secondary) = if file_tool { ("path", "cwd") } else { ("cwd", "path") };
    [primary, secondary].into_iter().find_map(|key| {
        arguments
            .get(key)?
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}
