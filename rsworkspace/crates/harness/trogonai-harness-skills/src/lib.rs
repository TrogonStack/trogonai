#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Skills: prompt fragments a workspace ships, and the rules for reading them.
//!
//! [`contract`] does no I/O beyond one bounded prefix read, and borrows every
//! string it reports out of the caller's buffer, so a directory scan reading
//! hundreds of candidates allocates for the ones it keeps.

#![forbid(unsafe_code)]

pub mod authority;
pub mod commands;
pub mod content;
pub mod contract;
pub mod diagnostic;
pub mod discovery;
pub mod display;
#[cfg(test)]
pub(crate) mod hooked_directories;
pub mod host_catalog;
pub mod install;
pub mod install_source;
pub mod invocation;
pub mod invocation_error;
pub mod load;
pub mod load_log;
pub mod menu;
pub mod preparation;
pub mod prompt_section;
pub mod reference;
pub mod resource;
pub mod resource_error;
pub mod resource_limit;
pub mod roots;
pub mod runtime;
pub mod skill;
pub(crate) mod skill_files;
pub mod skill_host;
pub mod skill_prompt;
pub mod skill_use;
pub mod summary;
pub mod turn_hint;

pub use authority::{
    SYMLINK_AUTHORITIES_VAR, SharedSymlinkAuthorities, SymlinkAuthorities, canonical_path_has_read_authority,
    external_symlink_authorities, path_contains_dot_dot, path_inside_read_authorities,
};
pub use commands::{
    Command, CommandRequest, CommandResult, InstallCommand, InstallResult, Notice, Provider, ProviderError,
};
pub use content::{DEFAULT_SKILL_RESOURCE, SkillResourceRead, skill_content};
pub use contract::{
    BlockDescription, ExecuteOutput, InvalidMetadataCause, InvalidSkillName, InvalidSkillNameError,
    MAX_DESCRIPTION_BYTES, MAX_FRONTMATTER_BYTES, MAX_NAME_BYTES, MetadataPrefixError, MetadataStatus, ParsedSkillFile,
    RootPolicy, RootRelativePath, RootSpec, SkillLocationError, SkillLocations, SkillMetadata, SkillMetadataResult,
    SkillSource, frontmatter_header_start, invalid_skill_name_cause, parse_skill_file, read_metadata_prefix,
    resolve_metadata, resource_path_or_main, validate_managed_skill_name,
};
pub use diagnostic::{
    DIAGNOSTIC_NOTICE_ITEM_COUNT, DIAGNOSTIC_PATH_MAX_BYTES, InvalidResourcePath, InvalidResourcePathError,
    SKILL_FILE_NAME, SkillDiagnostic, SkillDiagnosticCause, SkillDiagnosticScope, diagnostic_summary,
    resource_is_skill_file, skill_resource_segments, trace_diagnostics,
};
pub use discovery::{
    SkillCandidateOpening, SkillDiscovery, linked_candidate_refusal, load_explicit_skill_roots,
    load_explicit_skill_roots_with_authorities, load_visible_skills, load_visible_skills_with_authorities,
    open_validated_skill_candidate, open_validated_skill_candidate_with_authorities, skill_file_refusal,
};
pub use display::{CONTENT_NAME_PREFIX, display_name_from_output};
pub use host_catalog::{
    HostSkill, HostSkillRead, HostSkillReadError, HostSkillReadRequest, SkillCatalog, SkillError, SkillLimits,
};
pub use install::{
    FetchFailed, FetchFailedError, InstallError, InstallHost, ManagedSkills, NoSkillFetcher, SkillFetcher,
};
pub use install_source::{InstallSource, InstallSourceError, looks_like_install_command};
pub use invocation::{
    Catalog, DISCOVERY_MODEL_NOTICE, ExplicitBinding, ExplicitPromptSection, LoadedSkillFile, PlannedSkill,
    SkillExecution, SkillLoad, SkillLoadTarget, SkillOutput, append_explicit_load_row, attach_discovery_notice,
    context_limit_failure, discovery_notice, explicit_binding_plan, explicit_prompt_section, plan_skill_load,
    planned_explicit_bindings, primary_budget,
};
pub use invocation_error::{ambiguous_skill, exact_skill_not_found, missing_skill, skill_location_mismatch};
pub use load::{LoadEnv, LoadMode, SkillRequest, load_skill, load_whole_by_location};
pub use load_log::SkillLoadLog;
pub use menu::{
    MAX_QUERY_BYTES, MAX_VISIBLE_ROWS, MenuEntry, MenuOrigin, MenuView, NameCompletion, SkillMenu, SourceFilter,
    first_name_completion,
};
pub use preparation::{
    CallPreparation, MissingSkillLocation, MissingSkillLocationError, PreparedSkill, prepare_identity,
};
pub use prompt_section::{PromptSection, build_prompt_section};
pub use reference::{ExplicitSelection, collect_explicit_skill_selections, match_explicit_skill_indices};
pub use resource::{
    read_skill_resource, read_skill_resource_with_ceiling, revalidate_primary_skill_identity, skill_resource_path,
};
pub use resource_error::SkillResourceError;
pub use resource_limit::{
    skill_chunk_blocked_marker, skill_chunk_notice, skill_file_blocked_marker, skill_file_blocked_notice,
    write_skill_file_blocked_marker,
};
pub use roots::{
    GLOBAL_ROOTS, ROOT_POLICY, SkillRoot, WORKSPACE_ROOTS, visible_skill_roots, visible_skill_roots_within,
    workspace_skill_file_source, workspace_skill_root_of,
};
pub use runtime::SkillRuntime;
pub use skill::{Skill, SkillGroup, SkillName, SkillResolution, display_source, resolve_skill};
pub use skill_host::{SkillDirectory, SkillHost};
pub use skill_prompt::{
    SkillPromptLocations, SkillPromptSection, build_skill_prompt, build_skills_system_prompt_section_with_limits,
};
pub use skill_use::skill_use;
pub use summary::{SkillSummaryStyles, list_skills_summary, list_skills_summary_styled};
pub use turn_hint::turn_hint;
