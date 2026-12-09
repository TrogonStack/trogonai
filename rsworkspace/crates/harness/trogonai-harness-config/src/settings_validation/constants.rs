/// The most a settings file may hold.
///
/// A settings file is small by nature, and one that is not is either damaged or
/// somebody else's. The store applies this to the bytes on the way in and to the
/// candidate on the way out.
pub const MAX_SETTINGS_BYTES: usize = 64 * 1024;

pub(crate) const WORKSPACES_KEY: &str = "workspaces";

pub(crate) const DIRECTORIES_KEY: &str = "additional_directories";

pub(crate) const PROMPT_HISTORY_KEY: &str = "prompt_history";

pub(crate) const STATUSLINE_KEY: &str = "statusLine";

/// The keys that hold nothing but true or false.
pub(crate) const BOOLEAN_KEYS: [&str; 14] = [
    "context",
    "fast_mode",
    "auto_upgrade",
    "slash_menu_categories",
    "collapse_tool_calls",
    "session_titles",
    "startup_scrollback",
    "yolo_acknowledged",
    "provider_strict",
    "subagent_worktrees",
    "project_notes",
    "session_history",
    "notes_review",
    "prompt_cache_keepalive",
];
