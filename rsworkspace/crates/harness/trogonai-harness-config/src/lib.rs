//! What a session was configured to do.
//!
//! [`ContextLimits`](context_limits) is the part that matters most. Every limit
//! is a byte count with a source attached, so a session can say not just how
//! much of a skill it will read but who decided that, and no limit can exceed
//! the emergency ceiling no matter which of those decided it.

#![forbid(unsafe_code)]

pub mod catalog;
pub mod checks;
pub mod configured_provider;
pub mod context_limits;
pub mod detailed;
pub mod diagnostics;
pub mod history_budget;
pub mod language_servers;
pub mod layers;
pub mod loader;
pub mod menu;
pub mod model_preferences;
pub mod paths;
pub mod project_mcp;
pub mod prompt;
pub mod provider_prompt;
pub mod reconstruction_budget;
pub mod running_subagents;
pub mod settings;
pub mod settings_backups;
pub mod settings_document;
mod settings_model;
pub mod settings_parse;
mod settings_parse_error;
pub mod settings_patch;
pub mod settings_registry;
pub mod settings_store;
pub mod settings_validation;
pub mod skill_authorities;
pub mod sound;
pub mod stable_prompt;
pub mod startup_status;
pub mod steps;
pub mod turn_tokens;

pub mod workspace_directories;

pub use catalog::{
    Category, Change, Item, SettingId, Snapshot, Spec, cycled, filtered_count, item_at, items, option_at, option_count,
    options, selected_option_index,
};
pub use checks::{CHECKS_KEY, Check, Checks};
pub use configured_provider::{
    Auth, Definition, MAX_ID_BYTES, ModelMetadata, ParseError, PlanUsage, Protocol, Registry, ToolChoiceMode,
    validate_id, validate_model_id,
};
pub use context_limits::{
    ContextLimitError, EMERGENCY_CEILING_BYTES, Limit, LimitOverride, LimitSource, Limits, Name, Overrides, Resolved,
    parse_json_object, parse_override,
};
pub use detailed::{
    DetailedLoad, DetailedSettings, InvalidDirectoriesError, PermissionSourceViews, RuleOrigin, SavedDirectories,
    SavedDirectoriesOutcome, merge_workspace_overrides, read_saved_directories,
};
pub use diagnostics::{ConfigDiagnostic, ConfigDiagnosticCause, ConfigLayer};
pub use history_budget::{
    DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS, HISTORY_CONTEXT_BUDGET_WINDOW_DIVISOR, history_context_budget_tokens,
    latest_compaction_count,
};
pub use language_servers::{
    LANGUAGE_SERVER_DIAGNOSTICS_KEY, LANGUAGE_SERVERS_KEY, LanguageServer, LanguageServerApprovals,
    LanguageServerSeverity, LanguageServerTimings, LanguageServers, PendingLanguageServer, PendingReason,
    WorkspaceServerTrust,
};
pub use layers::{
    ConfigSource, ConfigSources, ProviderModelSources, SourcedSetting, has_legacy_workspace_preferences,
    ignored_project_profile_settings, is_profile_only_setting_key,
};
pub use loader::{LoadError, SettingsLoader, diagnostic_cause, load_configured_providers};
pub use menu::{Choice, ChoiceMenu, Menu, STATUSLINE_CHOICES, StatuslineChoice, StatuslineMenu, statusline_menu};
pub use model_preferences::{MAX_PREFERENCES, ModelPreferences, TooManyModelPreferencesError};
pub use paths::{ConfigPaths, PathsError, WORKSPACE_SETTINGS_FILE, user_settings_path};
pub use project_mcp::{
    LoadProjectMcpChoicesError, ProjectMcpAction, ProjectMcpChoiceLoad, ProjectMcpMutationOutcome,
    load_project_mcp_choices, load_project_mcp_choices_from_store,
};
pub use prompt::{
    PromptPolicy, PromptScope, RESPONSE_LANGUAGE_CONTROL, RESPONSE_LANGUAGE_CORRECTION_CONTROL,
    RESPONSE_LANGUAGE_FAILURE_NOTICE, ResolvedPrompt,
};
pub use provider_prompt::{
    ProviderPrompt, build_provider_prompt, build_provider_prompt_for_compaction_window,
    build_provider_prompt_with_response_language_control,
};
pub use reconstruction_budget::{
    RECONSTRUCTION_CANDIDATE_LIMIT, RECONSTRUCTION_READ_LIMIT, ReconstructionAdmission, ReconstructionBudget,
    loads_project_instruction_files,
};
pub use running_subagents::{DEFAULT_RUNNING_SUBAGENTS, MaxRunningSubagents};
pub use settings::{
    DEFAULT_REVIEW_MODEL, ProviderResolveError, ReviewBackend, Settings, TypeSafeReviewAccount,
    apply_process_provider_override, apply_provider_routing_env_override, apply_review_model_env_override,
    provider_env_override, resolve_provider_selection,
};
pub use settings_backups::{
    CopyError, CopyKind, DirectoryError, Fingerprint, NONCE_BYTES, SequenceExhaustedError, copies_to_prune, copy_name,
    fingerprint, holds_copy_with_fingerprint, newer_than, next_sequence, next_sequence_in, prune_copies, save_copy,
    sequence_of, taken_at,
};
pub use settings_document::{
    DocumentError, MigrationFields, PatchApplication, UserPreferenceField, apply_permission_mutation,
    apply_project_mcp_mutation, apply_user_patch, apply_workspace_directory_mutation, render_document,
};
pub use settings_parse::{SettingsLayer, SettingsParseError, SettingsReader};
pub use settings_patch::{
    AllowlistResetScope, Availability, CredentialSourcePatch, DurablePath, InvalidField, InvalidFieldError,
    LanguageServerTrustAction, LanguageServerTrustMutation, MAX_MCP_SERVER_NAME_BYTES, MAX_MODEL_BYTES,
    ModelPreferencePatch, MutationMode, OpenMode, PermissionMutation, PermissionPatch, PermissionScope,
    ProjectMcpMutation, SettingsModel, SettingsMutation, SettingsScope, StatuslineItem, StatuslineItemPatch,
    UserSettingsPatch, WorkspaceDirectoryMutation, WorkspaceDirectoryPatch, validate_mcp_server_name,
};
pub use settings_store::{
    CommitAttempt, CommitFailure, CommitOutcome, CommittedSettings, LegacyCleanup, PrimaryLoad, Store, StoreError,
    StoreHost,
};
pub use settings_validation::{CandidateError, MAX_SETTINGS_BYTES, validate_candidate};
pub use skill_authorities::{
    MAX_SKILL_SYMLINK_AUTHORITIES, SKILL_SYMLINK_AUTHORITIES_KEY, SkillSymlinkAuthorities, SkillSymlinkAuthoritiesError,
};
pub use sound::SoundLevel;
pub use stable_prompt::{StablePromptSections, append_stable_prompt_context};
pub use startup_status::{StartupStatusReader, StartupStatusSettings};
pub use steps::{DEFAULT_HEADLESS_STEPS, DEFAULT_SUBAGENT_STEPS, MaxAgentSteps};
pub use turn_tokens::{MaxSessionTokens, MaxTurnTokens};
pub use workspace_directories::{CommandError, CommandFailure, CommandFailureError, WorkspaceDirectories};
