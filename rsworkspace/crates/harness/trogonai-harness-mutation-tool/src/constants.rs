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
    description: "Create a file, or replace a whole small file, with complete contents; change part of an existing file with edit_file instead. Paths are workspace-relative.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""path":{"type":"string","description":"File path."},"#,
        r#""content":{"type":"string","description":"The complete contents."}"#,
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
    description: "Change an existing file by replacing one exact occurrence of old_string with new_string. old_string must match exactly, whitespace included, and occur once, so read the file first and include enough lines to make it unique. Paths are workspace-relative.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""path":{"type":"string","description":"File path."},"#,
        r#""old_string":{"type":"string","description":"Exact text to replace; must occur once."},"#,
        r#""new_string":{"type":"string","description":"Replacement text."}"#,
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
    description: "Create a directory and any missing parents, only where the task needs one. Paths are workspace-relative.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""path":{"type":"string","description":"Directory path."}"#,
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
    description: "Delete a file or empty directory, only when the request clearly requires removal. Paths are workspace-relative.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""path":{"type":"string","description":"File path."}"#,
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
    description: "Rename or move a file, keeping its contents; anything already at the new path is replaced. Paths are workspace-relative.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""old_path":{"type":"string","description":"Current path."},"#,
        r#""new_path":{"type":"string","description":"New path."}"#,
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
    description: "Copy one file, leaving the source unchanged; anything already at the destination is replaced. Paths are workspace-relative.",
    schema: concat!(
        r#"{"type":"object","properties":{"#,
        r#""source":{"type":"string","description":"File to copy."},"#,
        r#""destination":{"type":"string","description":"Where to write the copy."}"#,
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
