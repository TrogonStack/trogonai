//! `read_file` over the host's `workspace-read` file handles.

#![allow(
    clippy::result_large_err,
    reason = "the export contract's `CallError` is generated large"
)]

use sha2::{Digest, Sha256};
use trogonai_harness_text::read_view::{ReadSource, ReadView};

use crate::bindings::refusal;
use crate::bindings::trogonstack::trogonai_invocation::invocation_context::Invocation;
use crate::bindings::trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, CallRequest, ContentHash, Definition, FileRead, HostEffect,
    HostExecutionPolicy, HostReplayPolicy, Image, LabelArgKind, Outcome, PermissionTarget, Presentation, ReadCoverage,
    Risk, WorkspaceError, WorkspacePath,
};
use crate::bindings::trogonstack::trogonai_tool::workspace_read;
use crate::constants::{
    READ_DESCRIPTION as DESCRIPTION, READ_MAX_SNAPSHOT_FILE_BYTES as MAX_SNAPSHOT_FILE_BYTES, READ_SCHEMA as SCHEMA,
};
use crate::read::{self, Budget, Refused, Request};

pub(crate) use crate::constants::READ_NAME as NAME;

/// What the host is told about the tool.
pub(crate) fn definition() -> Definition {
    Definition {
        name: NAME.to_owned(),
        description: DESCRIPTION.to_owned(),
        input_schema_json: SCHEMA.to_owned(),
        risk: Risk::ReadOnly,
        approval_policy: ApprovalPolicy::Standard,
        permission_target: PermissionTarget::PathExisting,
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
            activity: ActivityKind::Read,
            action_label: "Reading".to_owned(),
            completed_action_label: "Read".to_owned(),
            label_arg_kind: LabelArgKind::Path,
            label_arg_default: "a file".to_owned(),
        },
        file_mutation: None,
    }
}

/// Reads one file of the admitted workspace, or the one approved file outside
/// it.
pub(crate) async fn call(context: Invocation, request: CallRequest) -> Result<Outcome, CallError> {
    let request = match Request::decode(&request.input_json) {
        Ok(request) => request,
        Err(Refused::Malformed(reason)) => return Err(CallError::InvalidArguments(reason)),
        Err(Refused::Answered(body)) => return Ok(refusal(body)),
    };
    let info = context.info();
    // An approved path outside the workspace is lent under an id of its own
    // and named by its canonical path, as the native tool names it. Any other
    // path is the workspace's to resolve, and the workspace refuses one that
    // leaves it.
    let (path, shown, external) = match workspace_read::target() {
        Some(target) => (target.path, target.shown, true),
        None => {
            let workspace_id = info
                .workspaces
                .first()
                .map(|workspace| workspace.value.clone())
                .ok_or_else(|| CallError::Failed("no workspace was admitted".to_owned()))?;
            (
                WorkspacePath {
                    workspace_id,
                    relative_path: request.path.clone(),
                },
                request.display_path(),
                false,
            )
        }
    };
    // The native tool names the path it resolved once resolution succeeded;
    // inside the workspace the host resolves as it opens, so a miss there is
    // still the requested path's to correct.
    let named = if external {
        shown.as_str()
    } else {
        request.path.as_str()
    };

    let file = match workspace_read::open(path).await {
        Ok(file) => file,
        Err(error) => return unreachable_file(error, named),
    };
    let metadata = match file.metadata().await {
        Ok(metadata) => metadata,
        Err(error) => return unreachable_file(error, named),
    };
    let bytes = match read_snapshot(&file, metadata.len).await {
        Ok(bytes) => bytes,
        Err(error) => return unreachable_file(error, named),
    };
    if context.cancelled() {
        return Err(CallError::Cancelled);
    }

    // Two ways to fall short of the file: the ceiling stopped the read, or
    // the file changed under it. Both leave a prefix, and a prefix is not
    // something a later overwrite may claim was read whole.
    let whole_file = metadata.len <= MAX_SNAPSHOT_FILE_BYTES && bytes.len() as u64 == metadata.len;
    let budget = Budget::within(info.limits.max_result_bytes, &shown);
    let view = ReadView::of(ReadSource {
        path: &shown,
        bytes: &bytes,
        file_len: metadata.len,
        whole_file,
        window: request.window,
        full_view: request.full_view,
        limits: budget.limits,
        image_budget: budget.image_bytes,
    });

    Ok(Outcome {
        content: view.body,
        images: view
            .image
            .map(|(media_type, data)| Image {
                media_type: media_type.to_owned(),
                data: data.to_vec(),
            })
            .into_iter()
            .collect(),
        is_error: false,
        touched_paths: Vec::new(),
        coverage: Some(match view.coverage {
            trogonai_harness_types::ReadCoverage::Partial => ReadCoverage::Partial,
            trogonai_harness_types::ReadCoverage::FileHashed => ReadCoverage::FileHashed,
            trogonai_harness_types::ReadCoverage::FileShown => ReadCoverage::FileShown,
        }),
        read: view.observed.map(|observed| FileRead {
            // The canonical path for an external read, which is the path a
            // later overwrite of it is checked against.
            path: if external { shown.clone() } else { request.path.clone() },
            modified_unix_millis: metadata.modified_unix_millis,
            content_hash: ContentHash {
                sha256: digest_sha256(observed),
            },
        }),
        observations: None,
    })
}

/// Reads the file's first bytes, up to the snapshot ceiling.
///
/// Each window asks for everything still wanted and takes what the host's own
/// per-read ceiling allows. A file that changes mid-read ends the snapshot
/// where it stood instead of failing the call.
async fn read_snapshot(file: &workspace_read::File, len: u64) -> Result<Vec<u8>, WorkspaceError> {
    let wanted = len.min(MAX_SNAPSHOT_FILE_BYTES);
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < wanted {
        let remaining = wanted - bytes.len() as u64;
        let window = u32::try_from(remaining).unwrap_or(u32::MAX);
        let chunk = match file.read(bytes.len() as u64, window).await {
            Ok(chunk) => chunk,
            Err(WorkspaceError::Conflict) => break,
            Err(error) => return Err(error),
        };
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    bytes.truncate(usize::try_from(wanted).unwrap_or(usize::MAX));
    Ok(bytes)
}

/// Answers for a file the host would not hand over.
///
/// A wrong path is the model's to correct and is answered with the body it
/// corrects from. A path outside the root is a refusal of authority, and stays
/// one so the host records it as a denial. The host answers
/// `PermissionDenied` only for policy: the workspace id was not admitted, or
/// the root or held file changed under the call. A file the host admitted but
/// the operating system refused arrives as `Failed` and is answered as
/// `grep_files` and `glob_files` answer it: the model is told so in the native
/// words, and the call is not recorded as a permission denial it could argue
/// with.
fn unreachable_file(error: WorkspaceError, path: &str) -> Result<Outcome, CallError> {
    match error {
        WorkspaceError::NotFound => Ok(refusal(read::failure("FileNotFound", path))),
        WorkspaceError::WrongKind => Ok(refusal(read::not_a_regular_file(path))),
        WorkspaceError::PermissionDenied | WorkspaceError::EscapedRoot => {
            Err(CallError::Denied("path is outside the admitted workspace".to_owned()))
        }
        WorkspaceError::Cancelled => Err(CallError::Cancelled),
        WorkspaceError::Failed => Ok(refusal(read::access_denied(path))),
        _ => Ok(refusal(read::failure("Unexpected", path))),
    }
}

fn digest_sha256(bytes: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().to_vec()
}
