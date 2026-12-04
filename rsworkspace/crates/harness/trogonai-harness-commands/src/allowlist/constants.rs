pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// What `/permissions` says when it cannot make sense of what was typed.
pub const PERMISSIONS_USAGE: &str = "usage: /permissions [ask|auto|yolo|reset]\n       /permissions remember <allow|deny> <tool-name> <arguments-json>\n       /permissions revoke <rule-id>";

/// The permission categories a rule may name without naming a tool.
///
/// A person may write `tool read` for a category no tool is called, so the
/// registry alone is not enough to tell a typo from a category.
pub(super) const ALLOWLIST_CATEGORIES: [&str; 13] = [
    "edit",
    "create_folder",
    "open_file",
    "rename_file",
    "copy_file",
    "read",
    "list",
    "glob",
    "grep",
    "skill",
    "memory",
    "semantic_search",
    trogonai_harness_permissions::WEB_SEARCH_PERMISSION,
];

/// The categories whose `*` means "anywhere in the workspace" rather than "any
/// target at all".
pub(super) const WORKSPACE_PATH_PERMISSIONS: [&str; 9] = [
    "edit",
    "create_folder",
    "open_file",
    "rename_file",
    "copy_file",
    "read",
    "list",
    "glob",
    "grep",
];
