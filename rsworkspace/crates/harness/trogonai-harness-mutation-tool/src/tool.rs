use crate::bindings::exports::trogonstack::trogonai_tool::tool::Guest;
use crate::bindings::trogonstack::trogonai_invocation::invocation_context::{Invocation, ToolAuthority};
#[cfg(any(tool_write, tool_create_folder, tool_delete_file, tool_rename_file, tool_copy_file))]
use crate::bindings::trogonstack::trogonai_tool::types::WorkspaceRevision;
use crate::bindings::trogonstack::trogonai_tool::types::{
    ApprovalPolicy, CallError, CallRequest, Definition, HostConcurrency, HostEffect, HostExecutionPolicy,
    HostReplayPolicy, LabelArgKind, Outcome, Presentation, WorkspaceError, WorkspacePath,
};
#[cfg(tool_rename_file)]
use crate::bindings::trogonstack::trogonai_tool::workspace_mutate::MoveChange;
#[cfg(any(tool_write, tool_edit))]
use crate::bindings::trogonstack::trogonai_tool::workspace_mutate::WriteChange;
use crate::bindings::trogonstack::trogonai_tool::workspace_mutate::{
    self, Authorization, Change, Precondition, Target,
};
#[cfg(tool_copy_file)]
use crate::bindings::trogonstack::trogonai_tool::workspace_mutate::{CopyChange, PermissionPolicy};
#[cfg(not(tool_delete_file))]
use crate::bindings::trogonstack::trogonai_tool::workspace_mutate::{DirectoryChange, DirectoryCreation};
use crate::bindings::trogonstack::trogonai_tool::workspace_read;
#[cfg(any(tool_write, tool_create_folder, tool_delete_file, tool_rename_file, tool_copy_file))]
use crate::bindings::trogonstack::trogonai_tool::workspace_read::EntryKind;

#[cfg(tool_edit)]
use crate::constants::MAX_READ_BYTES;
use crate::constants::{NAME, TOOL};
use serde_json::Value;

pub struct Component;

impl Guest for Component {
    fn describe() -> Definition {
        Definition {
            name: TOOL.name.to_owned(),
            description: TOOL.description.to_owned(),
            input_schema_json: TOOL.schema.to_owned(),
            risk: TOOL.risk,
            approval_policy: ApprovalPolicy::Standard,
            permission_target: TOOL.permission_target,
            requires_approval: true,
            available: true,
            provider_executed: false,
            runs_in_parallel: false,
            execution_policy: Some(HostExecutionPolicy {
                effect: HostEffect::Write,
                concurrency: Some(HostConcurrency::Serial),
                // A change may have landed before its result was recorded, and
                // an edit whose new text contains its old text applies again,
                // so a session that cannot account for a call must not repeat it.
                replay: HostReplayPolicy::Never,
            }),
            advertised: false,
            guidance: None,
            presentation: Presentation {
                activity: TOOL.activity,
                action_label: TOOL.action_label.to_owned(),
                completed_action_label: TOOL.completed_action_label.to_owned(),
                label_arg_kind: LabelArgKind::Path,
                label_arg_default: TOOL.label_arg_default.to_owned(),
            },
            file_mutation: Some(TOOL.file_mutation),
        }
    }

    async fn call(context: Invocation, authority: ToolAuthority, request: CallRequest) -> Result<Outcome, CallError> {
        if !authority.valid() {
            return Err(CallError::Denied("tool authority was already consumed".to_owned()));
        }
        if authority.tool().value != NAME || request.name != NAME {
            return Err(CallError::Unsupported(format!(
                "this component only implements `{NAME}`"
            )));
        }
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }

        let input: Value = serde_json::from_str(&request.input_json)
            .map_err(|error| CallError::InvalidArguments(error.to_string()))?;
        let workspace_id = context
            .info()
            .workspaces
            .first()
            .map(|workspace| workspace.value.clone())
            .ok_or_else(|| CallError::Failed("no workspace was admitted".to_owned()))?;
        let at = |relative_path: String| WorkspacePath {
            workspace_id: workspace_id.clone(),
            relative_path,
        };

        run(&input, &at, &context).await
    }
}

/// Writes or edits the approved file, creating its missing parents first.
#[cfg(any(tool_write, tool_edit))]
async fn run(input: &Value, at: &impl Fn(String) -> WorkspacePath, context: &Invocation) -> Result<Outcome, CallError> {
    let path = path_field(input, "path")?;
    let Prepared {
        message,
        precondition,
        bytes,
        parent,
    } = prepare(input, &path, at).await?;
    if context.cancelled() {
        return Err(CallError::Cancelled);
    }
    if let Some(parent) = parent {
        settle(Change::CreateDirectory(DirectoryChange {
            target: Target {
                path: at(parent),
                expected: Precondition::Absent,
            },
            creation: DirectoryCreation::Parents,
        }))
        .await?;
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }
    }
    settle(Change::Write(WriteChange {
        target: Target {
            path: at(path.clone()),
            expected: precondition,
        },
        bytes,
    }))
    .await?;

    Ok(Outcome {
        content: message,
        images: Vec::new(),
        is_error: false,
        touched_paths: vec![path],
        coverage: None,
        read: None,
        observations: None,
    })
}

/// Brings the approved directory into existence with its missing parents.
///
/// The answers are the native tool's, sentence for sentence: an existing
/// directory is success and changes nothing, and anything else in the way
/// is a failure the model can act on by choosing another path.
#[cfg(tool_create_folder)]
async fn run(input: &Value, at: &impl Fn(String) -> WorkspacePath, context: &Invocation) -> Result<Outcome, CallError> {
    let path = path_field(input, "path")?;
    let shown = path.trim_end_matches('/').to_owned();
    let exists = || format!("directory already exists: {shown}");
    match stat_kind(at(path.clone())).await? {
        Some((EntryKind::Directory, _)) => return Ok(created(exists(), Vec::new())),
        Some(_) => {
            return Err(CallError::Failed(format!(
                "create_folder failed: target exists and is not a directory: {shown}"
            )));
        }
        None => {}
    }
    if context.cancelled() {
        return Err(CallError::Cancelled);
    }
    let change = Change::CreateDirectory(DirectoryChange {
        target: Target {
            path: at(path.clone()),
            expected: Precondition::Absent,
        },
        creation: DirectoryCreation::Parents,
    });
    match settle(change).await {
        Ok(()) => Ok(created(format!("created {shown}"), vec![path])),
        // Something made the path between the look and the commit. A
        // directory there is what was asked for, as it is natively.
        Err(Unsettled::Workspace(WorkspaceError::AlreadyExists | WorkspaceError::Conflict)) => {
            match stat_kind(at(path)).await? {
                Some((EntryKind::Directory, _)) => Ok(created(exists(), Vec::new())),
                _ => Err(CallError::Failed(format!(
                    "create_folder failed: target exists and is not a directory: {shown}"
                ))),
            }
        }
        Err(Unsettled::Workspace(
            error @ (WorkspaceError::PermissionDenied | WorkspaceError::EscapedRoot | WorkspaceError::Cancelled),
        )) => Err(map_workspace_error(error)),
        Err(Unsettled::Denied) => Err(Unsettled::Denied.into()),
        Err(Unsettled::Workspace(_)) => Err(CallError::Failed(format!("create_folder failed: {shown}"))),
    }
}

/// Removes the approved file or empty directory, as it was when it was
/// looked at.
///
/// The answers are the native tool's, sentence for sentence. The removal
/// is held to the revision the look returned, so an entry replaced in
/// between is refused rather than deleted in its place.
#[cfg(tool_delete_file)]
async fn run(input: &Value, at: &impl Fn(String) -> WorkspacePath, context: &Invocation) -> Result<Outcome, CallError> {
    let path = path_field(input, "path")?;
    let shown = path.trim_end_matches('/').to_owned();
    let failed = || CallError::Failed(format!("delete_file failed: {shown}"));
    let Some((kind, revision)) = stat_kind(at(path.clone())).await? else {
        return Err(CallError::Failed(format!(
            "delete_file failed: path not found: {shown}"
        )));
    };
    if matches!(kind, EntryKind::Directory) {
        // Emptiness is asked for directly: one name is enough to refuse.
        let children = workspace_read::entries(at(path.clone()), 1)
            .await
            .map_err(|_| failed())?;
        if !children.entries.is_empty() || children.truncated {
            return Err(CallError::Failed(format!(
                "delete_file failed: directory not empty: {shown}"
            )));
        }
    }
    if context.cancelled() {
        return Err(CallError::Cancelled);
    }
    let change = Change::Remove(Target {
        path: at(path.clone()),
        expected: Precondition::Matches(revision),
    });
    match settle(change).await {
        Ok(()) => Ok(created(format!("deleted {shown}"), vec![path])),
        Err(Unsettled::Workspace(
            error @ (WorkspaceError::PermissionDenied | WorkspaceError::EscapedRoot | WorkspaceError::Cancelled),
        )) => Err(map_workspace_error(error)),
        Err(Unsettled::Denied) => Err(Unsettled::Denied.into()),
        Err(Unsettled::Workspace(_)) => Err(failed()),
    }
}

/// Moves or copies the approved source to the approved destination.
///
/// The answers are the native tools', sentence for sentence. The source is
/// held to the revision the look returned, and the destination to what was
/// there, so an entry replaced in between is refused rather than moved,
/// copied or overwritten in its place.
#[cfg(any(tool_rename_file, tool_copy_file))]
async fn run(input: &Value, at: &impl Fn(String) -> WorkspacePath, context: &Invocation) -> Result<Outcome, CallError> {
    #[cfg(tool_rename_file)]
    let (source_field, destination_field, verb, past) = ("old_path", "new_path", "rename", "renamed");
    #[cfg(tool_copy_file)]
    let (source_field, destination_field, verb, past) = ("source", "destination", "copy", "copied");
    let source = path_field(input, source_field)?;
    let destination = path_field(input, destination_field)?;
    let from = source.trim_end_matches('/').to_owned();
    let to = destination.trim_end_matches('/').to_owned();
    let failed = || CallError::Failed(format!("{NAME} failed: {from}"));
    let unable = |name: &str| CallError::Failed(format!("Unable to {verb}: {from} -> {to} ({name})"));

    let Some((source_kind, source_revision)) = stat_kind(at(source.clone())).await? else {
        return Err(CallError::Failed(format!(
            "Unable to resolve {verb} source: {from} (FileNotFound)"
        )));
    };
    #[cfg(tool_copy_file)]
    if !matches!(source_kind, EntryKind::File) {
        return Err(failed());
    }
    #[cfg(tool_rename_file)]
    let _ = source_kind;
    let expected = match stat_kind(at(destination.clone())).await? {
        None => Precondition::Absent,
        // A copy writes a file; it cannot replace a directory.
        #[cfg(tool_copy_file)]
        Some((EntryKind::Directory, _)) => return Err(failed()),
        Some((_, revision)) => Precondition::Matches(revision),
    };
    let parent = match missing_parent(&destination, at).await {
        Ok(parent) => parent,
        Err(_) => return Err(unable("NotDir")),
    };
    if context.cancelled() {
        return Err(CallError::Cancelled);
    }
    if let Some(parent) = parent {
        let made = settle(Change::CreateDirectory(DirectoryChange {
            target: Target {
                path: at(parent),
                expected: Precondition::Absent,
            },
            creation: DirectoryCreation::Parents,
        }))
        .await;
        match made {
            Ok(()) => {}
            Err(Unsettled::Workspace(error)) if refused_as_such(&error) => {
                return Err(map_workspace_error(error));
            }
            Err(Unsettled::Denied) => return Err(Unsettled::Denied.into()),
            Err(Unsettled::Workspace(error)) => return Err(unable(error_name(&error))),
        }
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }
    }
    let source_target = Target {
        path: at(source.clone()),
        expected: Precondition::Matches(source_revision),
    };
    let destination_target = Target {
        path: at(destination.clone()),
        expected,
    };
    #[cfg(tool_rename_file)]
    let change = Change::Rename(MoveChange {
        source: source_target,
        destination: destination_target,
    });
    #[cfg(tool_copy_file)]
    let change = Change::Copy(CopyChange {
        source: source_target,
        destination: destination_target,
        // A native copy writes a new file, which takes the host's defaults.
        permissions: PermissionPolicy::HostDefaults,
    });
    #[cfg(tool_rename_file)]
    let touched = vec![source, destination];
    #[cfg(tool_copy_file)]
    let touched = vec![destination];
    match settle(change).await {
        Ok(()) => Ok(created(format!("{past} {from} -> {to}"), touched)),
        Err(Unsettled::Workspace(error)) if refused_as_such(&error) => Err(map_workspace_error(error)),
        Err(Unsettled::Denied) => Err(Unsettled::Denied.into()),
        Err(Unsettled::Workspace(_)) => Err(failed()),
    }
}

/// The host refusals that keep their own kind rather than becoming the
/// tool's generic failure: the model's answer to them is different.
#[cfg(any(tool_rename_file, tool_copy_file))]
fn refused_as_such(error: &WorkspaceError) -> bool {
    matches!(
        error,
        WorkspaceError::PermissionDenied | WorkspaceError::EscapedRoot | WorkspaceError::Cancelled
    )
}

/// The name the native tools give a host failure, in their parenthesis.
#[cfg(any(tool_rename_file, tool_copy_file))]
fn error_name(error: &WorkspaceError) -> &'static str {
    match error {
        WorkspaceError::NotFound => "FileNotFound",
        WorkspaceError::PermissionDenied | WorkspaceError::EscapedRoot => "AccessDenied",
        WorkspaceError::WrongKind => "NotDir",
        WorkspaceError::AlreadyExists => "PathAlreadyExists",
        _ => "Unexpected",
    }
}

#[cfg(any(tool_create_folder, tool_delete_file, tool_rename_file, tool_copy_file))]
fn created(content: String, touched_paths: Vec<String>) -> Outcome {
    Outcome {
        content,
        images: Vec::new(),
        is_error: false,
        touched_paths,
        coverage: None,
        read: None,
        observations: None,
    }
}

#[cfg(any(tool_write, tool_edit))]
struct Prepared {
    message: String,
    precondition: Precondition,
    bytes: Vec<u8>,
    parent: Option<String>,
}

/// Why a staged change was not applied.
///
/// Kept apart from `CallError` so a tool can answer a race differently from
/// a refusal before it is turned into what the model reads.
enum Unsettled {
    Workspace(WorkspaceError),
    Denied,
}

impl From<Unsettled> for CallError {
    fn from(unsettled: Unsettled) -> Self {
        match unsettled {
            Unsettled::Workspace(error) => map_workspace_error(error),
            Unsettled::Denied => CallError::Denied("the host did not authorize the staged change".to_owned()),
        }
    }
}

async fn settle(change: Change) -> Result<(), Unsettled> {
    let staged = workspace_mutate::stage(change).await.map_err(Unsettled::Workspace)?;
    match staged.authorize().await.map_err(Unsettled::Workspace)? {
        Authorization::Allowed => staged.commit().await.map_err(Unsettled::Workspace),
        Authorization::Denied => {
            staged.abort();
            Err(Unsettled::Denied)
        }
    }
}

#[cfg(any(tool_write, tool_create_folder, tool_delete_file, tool_rename_file, tool_copy_file))]
async fn stat_kind(path: WorkspacePath) -> Result<Option<(EntryKind, WorkspaceRevision)>, CallError> {
    match workspace_read::stat(path).await {
        Ok(metadata) => Ok(Some((metadata.kind, metadata.revision))),
        Err(WorkspaceError::NotFound) => Ok(None),
        Err(error) => Err(map_workspace_error(error)),
    }
}

#[cfg(tool_write)]
async fn prepare(input: &Value, path: &str, at: &impl Fn(String) -> WorkspacePath) -> Result<Prepared, CallError> {
    let content = string_field(input, "content")?;
    let (precondition, parent) = match stat_kind(at(path.to_owned())).await? {
        Some((EntryKind::File, revision)) => (Precondition::Matches(revision), None),
        Some(_) => {
            return Err(CallError::Failed("path is not a regular file".to_owned()));
        }
        None => (Precondition::Absent, missing_parent(path, at).await?),
    };
    Ok(Prepared {
        message: format!("wrote {path} ({} bytes)", content.len()),
        precondition,
        bytes: content.into_bytes(),
        parent,
    })
}

#[cfg(any(tool_write, tool_rename_file, tool_copy_file))]
async fn missing_parent(path: &str, at: &impl Fn(String) -> WorkspacePath) -> Result<Option<String>, CallError> {
    let Some((parent, _)) = path.trim_end_matches('/').rsplit_once('/') else {
        return Ok(None);
    };
    if parent.is_empty() {
        return Ok(None);
    }
    match stat_kind(at(parent.to_owned())).await? {
        None => Ok(Some(parent.to_owned())),
        Some((EntryKind::Directory, _)) => Ok(None),
        Some(_) => Err(CallError::Failed("parent of the path is not a directory".to_owned())),
    }
}

#[cfg(tool_edit)]
async fn prepare(input: &Value, path: &str, at: &impl Fn(String) -> WorkspacePath) -> Result<Prepared, CallError> {
    let edits = edits_field(input)?;
    let file = workspace_read::open(at(path.to_owned()))
        .await
        .map_err(map_workspace_error)?;
    let metadata = file.metadata().await.map_err(map_workspace_error)?;
    if metadata.len > MAX_READ_BYTES {
        return Err(CallError::Failed(format!(
            "file is {} bytes, over the {MAX_READ_BYTES} byte edit limit",
            metadata.len
        )));
    }
    let bytes = read_whole(&file, metadata.len).await?;
    let before =
        String::from_utf8(bytes).map_err(|_| CallError::Failed("file contents are not valid UTF-8".to_owned()))?;
    let after = edited(before, &edits)?;
    Ok(Prepared {
        message: format!("edited {path} ({} bytes)", after.len()),
        precondition: Precondition::Matches(metadata.revision),
        bytes: after.into_bytes(),
        parent: None,
    })
}

/// The replacements a call names: `edits`, or the one `old_string` and
/// `new_string` pair.
#[cfg(tool_edit)]
fn edits_field(input: &Value) -> Result<Vec<(String, String)>, CallError> {
    let Some(edits) = input.get("edits") else {
        return Ok(vec![(
            string_field(input, "old_string")?,
            string_field(input, "new_string")?,
        )]);
    };
    if input.get("old_string").is_some() || input.get("new_string").is_some() {
        return Err(CallError::InvalidArguments(
            "give either old_string and new_string or edits, not both".to_owned(),
        ));
    }
    let edits = edits
        .as_array()
        .filter(|edits| !edits.is_empty())
        .ok_or_else(|| CallError::InvalidArguments("edits must be a non-empty array".to_owned()))?;
    edits
        .iter()
        .map(|edit| Ok((string_field(edit, "old_string")?, string_field(edit, "new_string")?)))
        .collect()
}

/// Applies the replacements in order, each to what the one before left; one
/// that does not apply refuses the whole call, naming it when there are several.
#[cfg(tool_edit)]
fn edited(before: String, edits: &[(String, String)]) -> Result<String, CallError> {
    let refused = |index: usize, reason: String| {
        CallError::Failed(if edits.len() == 1 {
            format!("edit_file failed: {reason}")
        } else {
            format!("edit_file failed: edits[{index}]: {reason}; no edits were applied")
        })
    };
    if let Some(index) = edits.iter().position(|(old, new)| old == new) {
        return Err(refused(index, "old_string and new_string are identical".to_owned()));
    }
    edits.iter().enumerate().try_fold(before, |text, (index, (old, new))| {
        replace_once(text, old, new).map_err(|reason| refused(index, reason))
    })
}

#[cfg(tool_edit)]
fn replace_once(mut text: String, old: &str, new: &str) -> Result<String, String> {
    let mut found = text.match_indices(old).map(|(start, _)| start);
    let Some(start) = found.next().filter(|_| !old.is_empty()) else {
        return Err("old_string not found in file".to_owned());
    };
    let others = found.count();
    if others > 0 {
        return Err(format!(
            "old_string is not unique (found {} occurrences), provide more context",
            others + 1
        ));
    }
    text.replace_range(start..start + old.len(), new);
    Ok(text)
}

#[cfg(tool_edit)]
async fn read_whole(file: &workspace_read::File, len: u64) -> Result<Vec<u8>, CallError> {
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < len {
        let remaining = len - bytes.len() as u64;
        let window = u32::try_from(remaining).unwrap_or(u32::MAX);
        let chunk = file
            .read(bytes.len() as u64, window)
            .await
            .map_err(map_workspace_error)?;
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() as u64 != len {
        return Err(CallError::Failed(format!(
            "read {} of {len} bytes; refusing to edit a partial file",
            bytes.len()
        )));
    }
    Ok(bytes)
}

/// A path argument, which must name something.
fn path_field(input: &Value, name: &str) -> Result<String, CallError> {
    let path = string_field(input, name)?;
    if path.is_empty() {
        return Err(CallError::InvalidArguments(format!("{name} must not be empty")));
    }
    Ok(path)
}

fn string_field(input: &Value, name: &str) -> Result<String, CallError> {
    input
        .get(name)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| CallError::InvalidArguments(format!("{name} must be a string")))
}

fn map_workspace_error(error: WorkspaceError) -> CallError {
    match error {
        WorkspaceError::NotFound => CallError::Failed("file was not found".to_owned()),
        WorkspaceError::PermissionDenied | WorkspaceError::EscapedRoot => {
            CallError::Denied("path is outside the admitted workspace".to_owned())
        }
        WorkspaceError::WrongKind => CallError::Failed("path is not a regular file".to_owned()),
        WorkspaceError::AlreadyExists => CallError::Failed("file appeared while it was being written".to_owned()),
        WorkspaceError::Conflict => {
            CallError::Failed("file changed since it was read; read it again and retry".to_owned())
        }
        WorkspaceError::LimitExceeded => CallError::Failed("content exceeds the host write ceiling".to_owned()),
        WorkspaceError::Cancelled => CallError::Cancelled,
        other => CallError::Failed(format!("workspace mutation failed: {other:?}")),
    }
}

crate::bindings::export!(Component with_types_in crate::bindings);
