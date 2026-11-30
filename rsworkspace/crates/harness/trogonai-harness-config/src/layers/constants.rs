/// The settings keys a project's committed file is not allowed to decide.
///
/// A project file travels with the code and is read by everyone who checks it
/// out, so it may describe the project and not the person: which model they
/// prefer, how their status line looks, or how much the runtime is allowed to do
/// without asking are theirs to set.
pub(crate) const PROFILE_ONLY_KEYS: [&str; 34] = [
    "checks",
    "model",
    "models",
    "provider",
    "providers",
    "codex_model",
    "grok_model",
    "review_model",
    "effort",
    "fast_mode",
    "fast_mode_model_bound",
    "slash_menu_categories",
    "collapse_tool_calls",
    "theme",
    "session_titles",
    "startup_scrollback",
    "prompt_history",
    "statusLine",
    "status_line",
    "notifications",
    "sound",
    "context_limits",
    "skill_match_fuzzy",
    "first_call_tool_choice",
    "auto_upgrade",
    "update_channel",
    "permission_mode",
    "credential_source",
    "yolo_acknowledged",
    "permission",
    "additional_directories",
    "skill_symlink_authorities",
    // A configured server is a command the runtime starts.
    "language_servers",
    "language_server_diagnostics",
];

/// The per-workspace keys a settings file used to be allowed to hold.
pub(crate) const LEGACY_WORKSPACE_KEYS: [&str; 7] = [
    "model",
    "effort",
    "fast_mode",
    "fast_mode_model_bound",
    "slash_menu_categories",
    "collapse_tool_calls",
    "startup_scrollback",
];
