use crate::bindings::trogonstack::trogonai_tool::types::{ActivityKind, FileMutation, PermissionTarget, Risk};

/// The fixed half of the one tool this component serves.
pub(crate) struct Tool {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) schema: &'static str,
    pub(crate) risk: Risk,
    pub(crate) permission_target: PermissionTarget,
    pub(crate) activity: ActivityKind,
    pub(crate) action_label: &'static str,
    pub(crate) completed_action_label: &'static str,
    pub(crate) label_arg_default: &'static str,
    pub(crate) file_mutation: FileMutation,
}

// This component reaches only the admitted workspace, so unlike the native
// tool it says nothing about external paths it could never be lent.
#[cfg(tool_write)]
pub(crate) const TOOL: Tool = Tool {
    name: "write_file",
    description: "Create or overwrite a file using complete contents. Paths are relative to the workspace root. When to use: add a new file or intentionally replace an entire generated/small file. When NOT to use: targeted edits to existing files, partial replacements, or deleting files.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""path":{"type":"string","description":"File path relative to the workspace root."},"#,
        r#""content":{"type":"string","description":"Complete file contents to write."}"#,
        r#"},"required":["path","content"]}"#
    ),
    risk: Risk::Irreversible,
    permission_target: PermissionTarget::PathCreateParent,
    activity: ActivityKind::Write,
    action_label: "Writing",
    completed_action_label: "Wrote",
    label_arg_default: "a file",
    file_mutation: FileMutation::Write,
};

#[cfg(tool_edit)]
pub(crate) const TOOL: Tool = Tool {
    name: "edit_file",
    description: "Edit an existing file by replacing one exact old_string occurrence with new_string. Paths are relative to the workspace root. When to use: make a focused patch after reading the file. When NOT to use: broad rewrites, ambiguous repeated text, generated formatting, missing files, or cross-file refactors.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""path":{"type":"string","description":"File path relative to the workspace root."},"#,
        r#""old_string":{"type":"string","description":"Exact text to find in the file. Must match exactly once."},"#,
        r#""new_string":{"type":"string","description":"Text to replace old_string with."}"#,
        r#"},"required":["path","old_string","new_string"]}"#
    ),
    risk: Risk::Irreversible,
    permission_target: PermissionTarget::PathExistingParent,
    activity: ActivityKind::Edit,
    action_label: "Editing",
    completed_action_label: "Edited",
    label_arg_default: "a file",
    file_mutation: FileMutation::Edit,
};

// The native tool's description and schema, less the external paths a
// component confined to its workspace cannot reach.
#[cfg(tool_create_folder)]
pub(crate) const TOOL: Tool = Tool {
    name: "create_folder",
    description: "Create a new directory, including needed parent folders. Paths are relative to the workspace root. When to use: prepare a path for new files or requested project structure. When NOT to use: create files, inspect directories, clean existing folders, or make speculative structure not requested by the task.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""path":{"type":"string","description":"Directory path relative to the workspace root."}"#,
        r#"},"required":["path"]}"#
    ),
    // A directory appearing in a tree is still a change to the tree, so it
    // asks, but removing an empty directory undoes it.
    risk: Risk::Reversible,
    permission_target: PermissionTarget::PathCreateParent,
    activity: ActivityKind::Write,
    action_label: "Creating",
    completed_action_label: "Created",
    label_arg_default: "a folder",
    file_mutation: FileMutation::CreateDirectory,
};

// The native tool's description and schema, less the external paths a
// component confined to its workspace cannot reach.
#[cfg(tool_delete_file)]
pub(crate) const TOOL: Tool = Tool {
    name: "delete_file",
    description: "Delete a file or empty directory after the user request clearly requires removal. Paths are relative to the workspace root. When to use: remove obsolete files, generated artifacts, or empty folders. When NOT to use: clean up uncertain state, delete non-empty trees, or modify contents that should be edited instead.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""path":{"type":"string","description":"File path relative to the workspace root."}"#,
        r#"},"required":["path"]}"#
    ),
    // What was deleted is gone, and the runtime cannot bring it back.
    risk: Risk::Irreversible,
    permission_target: PermissionTarget::PathExisting,
    activity: ActivityKind::Write,
    action_label: "Deleting",
    completed_action_label: "Deleted",
    label_arg_default: "a file",
    file_mutation: FileMutation::Remove,
};

// The native tools' descriptions and schemas, less the external paths a
// component confined to its workspace cannot reach.
#[cfg(tool_rename_file)]
pub(crate) const TOOL: Tool = Tool {
    name: "rename_file",
    description: "Rename or move a file while preserving its contents. Paths are relative to the workspace root. When to use: fulfill explicit rename, relocation, or organization requests. When NOT to use: copy-and-delete workflows, overwriting destinations, or content edits.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""old_path":{"type":"string","description":"Current file path relative to the workspace root."},"#,
        r#""new_path":{"type":"string","description":"New file path relative to the workspace root."}"#,
        r#"},"required":["old_path","new_path"]}"#
    ),
    // A rename replaces whatever the new name held, and the runtime cannot
    // bring that back.
    risk: Risk::Irreversible,
    // Two paths: the call is approved as a whole, as the native tool's is.
    permission_target: PermissionTarget::ToolName,
    activity: ActivityKind::Write,
    action_label: "Renaming",
    completed_action_label: "Renamed",
    label_arg_default: "a file",
    file_mutation: FileMutation::Rename,
};

#[cfg(tool_copy_file)]
pub(crate) const TOOL: Tool = Tool {
    name: "copy_file",
    description: "Copy one file without modifying the source. Paths are relative to the workspace root. When to use: duplicate templates, fixtures, or examples before editing the copy. When NOT to use: move files, overwrite uncertain destinations, clone directories, or read file contents.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""source":{"type":"string","description":"Source file path relative to the workspace root."},"#,
        r#""destination":{"type":"string","description":"Destination file path relative to the workspace root."}"#,
        r#"},"required":["source","destination"]}"#
    ),
    // A copy replaces whatever the destination held, and the runtime cannot
    // bring that back.
    risk: Risk::Irreversible,
    permission_target: PermissionTarget::ToolName,
    activity: ActivityKind::Write,
    action_label: "Copying",
    completed_action_label: "Copied",
    label_arg_default: "a file",
    file_mutation: FileMutation::Copy,
};

pub(crate) const NAME: &str = TOOL.name;

/// The native preparation's preimage bound
/// (`trogonai_harness_tooling::MAX_CONTENT_BYTES`). The host refuses a
/// larger file before this guest runs, so this only stops a guest from
/// buffering a file that grew between staging and commit.
#[cfg(tool_edit)]
pub(crate) const MAX_READ_BYTES: u64 = 16 * 1024 * 1024;
