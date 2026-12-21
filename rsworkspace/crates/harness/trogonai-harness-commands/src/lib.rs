//! The commands the runtime answers to.
//!
//! No allocator plumbing and no I/O, so this compiles for
//! `wasm32-unknown-unknown` alongside the rest of the core.

#![forbid(unsafe_code)]

pub mod allowlist;
pub mod builtin_specs;
pub mod catalog;
pub mod completion;
pub mod feedback;
#[cfg(test)]
mod fixture;
pub mod help;
pub mod info_panel;
pub mod model_search;
pub mod router;
pub mod session;
pub mod settings_notice;
pub mod spec;

pub use allowlist::{
    AllowlistKind, AllowlistTarget, AllowlistView, PERMISSIONS_USAGE, allowlist_change_notice,
    allowlist_reset_scope_label, has_allowlist_rules, is_known_allowlist_tool, parse_allowlist_reset_scope,
    parse_allowlist_target, parse_allowlist_view, permission_shadow_label, quoted_or_rest, split_first_word,
    starts_with_word, write_allowlist_rule_groups,
};
pub use builtin_specs::{
    HEADLESS_TOP_LEVEL_REGISTRY, JSON_OPTION, SLASH_REGISTRY, SLASH_SPECS, TOP_LEVEL_REGISTRY, TOP_LEVEL_SPECS,
};
pub use catalog::{
    HelpMenu, help_catalog_category_count, help_catalog_count, help_catalog_count_for_category, help_catalog_spec_at,
    help_catalog_spec_at_for_category,
};
pub use completion::{
    ArgCompletionCommand, allowlist_arg_completion_query, arg_completion_anchor, arg_completion_index_for_label,
    arg_completion_query, first_slash_completion, nth_slash_completion, nth_slash_completion_category,
    nth_slash_completion_description, nth_slash_completion_label, slash_completion_count, slash_completion_has_args,
    slash_completion_prefix,
};
pub use help::{
    HelpStyle, TOP_LEVEL_HELP_DEFAULT_WIDTH, render_slash_help, render_slash_welcome, render_top_level_command_help,
    render_top_level_help, render_top_level_help_with_style,
};
pub use info_panel::{InfoPanel, InfoPanelRow};
pub use model_search::{fuzzy_model_score, is_splitter, split_query_tokens};
pub use router::{CommandHandlers, ParsedCommand, parse, route};
pub use session::{
    Announcement, ModelAbilities, Persistence, PreferenceCommit, SessionCommandHost, SessionRecord, handle_allowlist,
    handle_history, handle_model, handle_permissions, handle_settings, permissions_panel, select_effort_from_settings,
    select_model_from_picker, show_status, status_panel, toggle_fast,
};
pub use settings_notice::{
    CommitAnnouncement, CommitReport, ReportedFailure, ResolutionFailure, RuntimeChange, post_commit_resolution_error,
    user_settings_commit_notice, user_settings_commit_unknown_source_notice, user_settings_failure_notice,
};
pub use spec::{
    CommandMatch, HelpEntrySummary, MCP_AUTH_USAGE, OptionDoc, SlashCatalogEntry, SlashKind, SlashPresentationCategory,
    SlashRegistry, SlashSpec, TopLevelExample, TopLevelFlag, TopLevelHelpEntry, TopLevelHelpGroup, TopLevelKind,
    TopLevelRegistry, TopLevelResource, TopLevelSpec, child_chat_slash_commands,
};
