/// Tools whose path arguments may deliberately name somewhere outside.
///
/// Everything not listed resolves against the workspace and must land inside it.
/// `list_files` is listed because the tool resolves and advertises external
/// paths: judged workspace-only, a rule could never match the absolute path it
/// lists, and an external listing was refused before any rule was read.
pub(super) const EXTERNAL_PATH_TOOLS: [&str; 6] = [
    "read_file",
    "list_files",
    "glob_files",
    "grep_files",
    "write_file",
    "edit_file",
];
