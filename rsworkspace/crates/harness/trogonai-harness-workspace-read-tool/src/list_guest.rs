//! `list_files` over the host's `workspace-read.directory`.

#![allow(
    clippy::result_large_err,
    reason = "the export contract's `CallError` is generated large"
)]

use trogonai_harness_workspace::{EntryKind, ListedEntry};

use crate::bindings::refusal;
use crate::bindings::trogonstack::trogonai_invocation::invocation_context::Invocation;
use crate::bindings::trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, CallRequest, Definition, HostEffect, HostExecutionPolicy,
    HostReplayPolicy, LabelArgKind, Outcome, PermissionTarget, Presentation, Risk, WorkspaceError, WorkspacePath,
};
use crate::bindings::trogonstack::trogonai_tool::workspace_read;
use crate::constants::{
    LIST_DESCRIPTION as DESCRIPTION, LIST_MAX_RAW_ENTRIES as MAX_RAW_ENTRIES, LIST_SCHEMA as SCHEMA,
};
use crate::list::{self, Request};

pub(crate) use crate::constants::LIST_NAME as NAME;

/// What the host is told about the tool.
pub(crate) fn definition() -> Definition {
    Definition {
        name: NAME.to_owned(),
        description: DESCRIPTION.to_owned(),
        input_schema_json: SCHEMA.to_owned(),
        risk: Risk::ReadOnly,
        approval_policy: ApprovalPolicy::Standard,
        permission_target: PermissionTarget::PathOptionalExisting,
        requires_approval: true,
        available: true,
        provider_executed: false,
        runs_in_parallel: false,
        execution_policy: Some(HostExecutionPolicy {
            effect: HostEffect::ReadOnly,
            // Each call gets a store of its own and only reads, so the host
            // runs a step's calls side by side at its default read-group
            // capacity.
            concurrency: None,
            // Reading again changes nothing, so a recovered session may repeat
            // a read it cannot account for.
            replay: HostReplayPolicy::Idempotent,
        }),
        advertised: false,
        guidance: None,
        presentation: Presentation {
            activity: ActivityKind::Listing,
            action_label: "Listing".to_owned(),
            completed_action_label: "Listed".to_owned(),
            label_arg_kind: LabelArgKind::Path,
            label_arg_default: "a directory".to_owned(),
        },
        file_mutation: None,
    }
}

/// Lists one directory level of the admitted workspace, or of the one
/// approved directory outside it.
pub(crate) async fn call(context: Invocation, request: CallRequest) -> Result<Outcome, CallError> {
    let request = Request::decode(&request.input_json).map_err(CallError::InvalidArguments)?;
    let target = match request.target() {
        Ok(target) => target,
        Err(body) => return Ok(refusal(body)),
    };
    // An approved directory outside the workspace is lent under an id of its
    // own and headed by its canonical path, as the native tool heads it.
    let (path, shown) = match workspace_read::target() {
        Some(admitted) => (admitted.path, admitted.shown),
        None => {
            let workspace_id = context
                .info()
                .workspaces
                .first()
                .map(|workspace| workspace.value.clone())
                .ok_or_else(|| CallError::Failed("no workspace was admitted".to_owned()))?;
            (
                WorkspacePath {
                    workspace_id,
                    relative_path: target.clone(),
                },
                target.clone(),
            )
        }
    };

    // Names and kinds only, as the native tool reads them: a listing opens no
    // child, so a child that cannot be read, or one too large to snapshot,
    // is still named. One read is the whole scan; past it the native tool
    // says the scan was limited rather than reading on, and so does this.
    let page = match workspace_read::entries(path, MAX_RAW_ENTRIES).await {
        Ok(page) => page,
        Err(error) => return unlistable(error, request.requested(), &shown),
    };
    if context.cancelled() {
        return Err(CallError::Cancelled);
    }

    let scan_limited = page.truncated;
    let entries = page
        .entries
        .into_iter()
        .map(|entry| ListedEntry::new(entry.name, kind(entry.kind)))
        .collect();
    Ok(Outcome {
        content: list::render(&shown, entries, scan_limited),
        images: Vec::new(),
        is_error: false,
        touched_paths: Vec::new(),
        coverage: None,
        read: None,
        observations: None,
    })
}

/// A link is reported as a link rather than as what it points at, because a
/// model deciding whether to follow it needs to know there is something to
/// follow.
fn kind(kind: workspace_read::EntryKind) -> EntryKind {
    match kind {
        workspace_read::EntryKind::Directory => EntryKind::Directory,
        workspace_read::EntryKind::Symlink => EntryKind::SymLink,
        workspace_read::EntryKind::File | workspace_read::EntryKind::Other => EntryKind::Other,
    }
}

/// Answers for a directory the host would not list.
///
/// A wrong path is the model's to correct and is answered in the native
/// words. A path outside the root is a refusal of authority, and stays one so
/// the host records it as a denial.
fn unlistable(error: WorkspaceError, requested: &str, target: &str) -> Result<Outcome, CallError> {
    match error {
        WorkspaceError::NotFound => Ok(refusal(list::unresolved(requested, "FileNotFound"))),
        WorkspaceError::WrongKind => Ok(refusal(list::unopened(target, "NotDir"))),
        WorkspaceError::PermissionDenied | WorkspaceError::EscapedRoot => {
            Err(CallError::Denied("path is outside the admitted workspace".to_owned()))
        }
        WorkspaceError::Cancelled => Err(CallError::Cancelled),
        WorkspaceError::LimitExceeded => Ok(refusal(list::unopened(target, "LimitExceeded"))),
        _ => Ok(refusal(list::unopened(target, "Unexpected"))),
    }
}
