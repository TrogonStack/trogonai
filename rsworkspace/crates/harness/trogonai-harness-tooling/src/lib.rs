#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Tool registry and dispatch.

#![forbid(unsafe_code)]

pub mod admission_context;
pub mod advertisement;
pub mod argument_mapping;
pub mod auto_review;
pub mod automatic_review;
pub mod builtin_modes;
pub mod call_target;
pub mod capability_retrieval;
mod clamp_policy;
pub mod command_admission;
pub mod command_artifact;
pub mod command_contract;
pub mod command_execution;
pub mod command_output;
pub mod command_policy;
pub mod command_replay;
pub mod command_route;
pub mod command_termination;
pub mod command_timeout;
pub mod compatibility;
pub mod current_branch;
pub mod devbox;
pub mod devbox_vercel;
pub mod direct_execution;
pub mod direct_output;
pub mod direct_run;
pub mod directory_artifacts;
pub mod dispatch;
pub mod display;
pub mod exact_approval;
pub mod foreground_session;
pub mod herdr;
pub mod hooks;
pub mod host_tool_runtime;
pub mod label;
pub mod lexical_relevance;
pub mod limits;
pub mod managed_execution;
pub mod managed_execution_contract;
pub mod mcp_dispatch;
pub mod mcp_dispatch_args;
pub mod mcp_feature_run;
pub mod mcp_features;
pub mod mcp_registry;
pub mod mcp_result;
pub mod mcp_tool_call;
pub mod mcp_tool_run;
pub mod model_output;
pub mod modes;
pub mod mutation;
pub mod mutation_admission;
pub mod mutation_apply;
pub mod mutation_arguments;
pub mod mutation_call;
pub mod mutation_change;
pub mod mutation_commit;
pub mod mutation_outcome;
pub mod mutation_permission;
pub mod mutation_preimage;
pub mod mutation_prepare;
pub mod mutation_prompt;
pub mod ordinary_admission;
pub mod permission_identity;
pub mod permission_outcome;
pub mod permission_prompt;
pub mod permission_state_action;
pub mod presentation;
pub mod process_tree;
pub mod proven_bindings;
pub mod provider_tool;
pub mod read_access;
pub mod read_reach;
pub mod read_result_label;
pub mod registry;
pub mod request_budget;
pub mod resolved_admission;
pub mod result_commit;
pub mod revalidation;
pub mod review_request;
pub mod run_command;
pub mod saved_output_sources;
pub mod script_command;
pub mod search_read_judge;
pub mod shell_execution;
pub mod shell_snapshot;
pub mod skill_preparation;
mod snapshot_replay;
pub mod stream_preview;
pub mod subagent_label;
pub mod target_resolution;
pub mod tool_admission;
pub mod tool_args;
pub mod tool_content;
pub mod trace;
pub mod tracked_mutations;
pub mod vision_failure;
pub mod vision_path;
pub mod vision_request;
pub mod web_fetch_cache;
pub mod web_fetch_content;
pub mod web_search_backends;
pub mod web_search_contract;
pub mod web_search_hits;
pub mod web_search_normalize;
pub mod web_search_policy;
pub mod web_search_provider;
pub mod web_search_runtime;

pub use admission_context::{AutomaticReview, OrdinaryAdmission};
pub use advertisement::{AdvertisedScope, Advertisement, GUIDANCE_SEPARATOR};
pub use auto_review::{
    auto_reviewable_change, creation_may_bypass_auto_review, file_mutation_permission_targets, may_bypass_auto_review,
    path_contains_component_sequence, sensitive_auto_write_target, targets_contain_configured_ask,
};
pub use builtin_modes::{DEFAULT_MODE_ID, builtin_mode_set, builtin_modes, default_mode_id};
pub use call_target::{AdvertisedDynamicTools, CallJudgement, CallTargetError, DynamicToolCatalog, NoDynamicTools};
pub use capability_retrieval::{
    DEFAULT_LIMIT as CAPABILITY_DEFAULT_LIMIT, Document as CapabilityDocument, Domain as CapabilityDomain,
    Kind as CapabilityKind, MAX_CURSOR_BYTES as CAPABILITY_MAX_CURSOR_BYTES, MAX_LIMIT as CAPABILITY_MAX_LIMIT,
    Match as CapabilityMatch, Page as CapabilityPage, RelevancePolicy as CapabilityRelevancePolicy,
    Request as CapabilityRequest, RetrieveError as CapabilityRetrieveError,
    ValidationError as CapabilityValidationError, retrieve as retrieve_capabilities,
};
pub use clamp_policy::OutputShape;
pub use command_admission::CommandExecutionMode;
pub use command_contract::{
    ChildTerm, RunCommandResult, SpilledCommandResultSnapshot, command_status_from_term, format_output_with_status,
    format_spilled_command_result,
};
pub use command_output::{
    CanonicalOutput, CanonicalRecord, Decoder, DecoderSink, MAX_FOREGROUND_RESULT_ENVELOPE_BYTES, Stream,
    TransformEvent, TransformKind, canonicalize_foreground_result, valid_foreground_status,
};
pub use command_policy::{
    DestructiveEffect, command_risk_note_for, command_safer_alternative_for, destructive_effect_for,
    semantic_exit_annotation,
};
pub use command_replay::CapturePolicy;
pub use command_route::{PreparedCommand, RouteError, RouteKind, prepare_authorized_route, validate_config_context};
pub use command_termination::{
    CollectedOutput, CollectedTermination, PlannedSignal, TerminationIntent, TerminationProtocol,
    TerminationSignalPlan, TerminationSignalScope, pending_termination_source, termination_signal_plan,
};
pub use command_timeout::{EffectiveCommandTimeout, effective_command_timeout};
pub use compatibility::{
    AmbiguousCompatibility, AmbiguousCompatibilityError, CompatibilityMatch, CompatibleCommand, RunCommandRequest,
    dispatch_compatible_command,
};
pub use devbox::{DevboxCommandResult, DevboxControl, DevboxError, DevboxOutcome, DevboxProvider};
pub use direct_output::{CHUNK_EMIT_THRESHOLD_BYTES, CallbackProjection, Delivery, DirectOutput, LiveChunk};
pub use direct_run::{
    DirectRunReport, RunControl, RunDeadline, Termination, TerminationCause, direct_result, elapsed_ms,
    environment_for_profile, foreground_status,
};
pub use dispatch::{
    Admission, AdmittedCall, DispatchOutcome, Dispatcher, PERMISSION_TRACE_SCOPE, ToolAuthorityProof,
    trace_denied_web_search,
};
pub use display::content_for_display;
pub use exact_approval::{exact_approval_grants, exact_file_mutation_grants};
pub use hooks::{HookRuntime, HookRuntimeView};
pub use host_tool_runtime::{
    HostFileMutation, HostToolExecutor, HostToolInvocation, HostToolRuntime,
    MAX_DESCRIPTION_BYTES as HOST_TOOL_MAX_DESCRIPTION_BYTES, MAX_NAME_BYTES as HOST_TOOL_MAX_NAME_BYTES,
    MAX_SCHEMA_BYTES as HOST_TOOL_MAX_SCHEMA_BYTES, ParseError as HostToolParseError,
};
pub use label::{
    ActionInput, MAX_RUN_COMMAND_ACTIVITY_BYTES, MAX_RUN_COMMAND_REFLOW_BYTES, RunCommandActivity,
    format_historical_terminal_display_target, format_run_command_detail_bounded, format_terminal_display_target,
    format_terminal_display_target_bounded, is_provider_search_alias, run_command_permission_label,
    web_fetch_progress_label, web_search_detail, web_search_progress_label,
};
pub use lexical_relevance::{
    MAX_QUERY_BYTES as LEXICAL_MAX_QUERY_BYTES, MAX_QUERY_TOKENS as LEXICAL_MAX_QUERY_TOKENS,
    PrepareError as LexicalPrepareError, PreparedQuery as LexicalPreparedQuery, Score as LexicalScore,
    contains_complete_identity, order as lexical_order, score as lexical_score,
};
pub use limits::{OutputLimit, TruncatedOutput};
pub use mcp_dispatch::{
    CAPABILITY_SEARCH, MCP_SEARCH_TOOLS, MCP_SELECT_TOOL, is_idle_search_tool, run_search, run_select,
};
pub use mcp_dispatch_args::{
    MCP_DISPATCH_RISK, McpSearchToolsInput, McpSelectToolInput, NO_MCP_RUNTIME, decode_search, decode_select,
    selected_tool_message, unselectable_tool_message,
};
pub use mcp_features::{
    FeatureSupport, INPUT_REQUIRED_FAILURE, MCP_FEATURES, MCP_FEATURES_RISK, McpFeaturesInput, OwnedFeatureArgument,
    decode as decode_features, is_input_required_failure, run as run_features,
};
pub use mcp_registry::{DYNAMIC_TOOL_DESCRIPTION, DynamicMcpTool, Resolution, resolve, unsupported_tool_message};
pub use model_output::{
    ModelOutput, PreparedModelOutput, model_projection_preserves_text, prepare_sanitized_output,
    prepare_with_truncation,
};
pub use modes::{DEFAULT_DENIAL_MESSAGE, Mode, Modes, PolicyDenial, ReadOnlyTools, ToolPolicy};
pub use mutation::{
    AuthorizedChange, CommitClaim, FileExecutionAuthorization, MutationBinding, MutationPrepareError, PrepareFailure,
    PrepareResult, PreparedContent, PreparedFileMutation, SemanticError, SemanticFailure,
};
pub use mutation_admission::{
    FileMutationAdmission, FileMutationPreflight, FileMutationRequest, PendingFileMutation, admit_file_mutation,
};
pub use mutation_call::{
    FileMutationActionIdentity, MutationCallError, MutationCallFailure, PreparedFileMutationCall,
    prepare_file_mutation_call,
};
pub use mutation_change::{MAX_CONTENT_BYTES, MAX_TOTAL_CONTENT_BYTES, MutationChange};
pub use mutation_outcome::{
    FileMutationVerdict, file_mutation_outcome, prepared_file_mutation_outcome, settle_file_mutation,
};
pub use mutation_permission::{AnsweredChange, HeldChange, PreparedMutationError, prepared_file_mutation_permission};
pub use mutation_preimage::read_approved_preimage;
pub use mutation_prepare::{
    TARGET_MISMATCH, TargetNoLongerApproved, TargetNoLongerApprovedError, approved_change,
    approved_target_still_matches, prepared_mutation,
};
pub use mutation_prompt::{
    FILE_MUTATION_LABEL, MutationPromptError, MutationPromptFailed, UnaskableMutation, UnaskableMutationError,
    file_mutation_outcome_asking, file_mutation_outcome_for_response, file_mutation_permission_request,
};
pub use ordinary_admission::default_run_command_outcome;
pub use permission_identity::{
    CallIdentityError, CallSubject, call_rule_key, file_mutation_display_identity, file_mutation_rule_key,
};
pub use permission_outcome::{ordinary_outcome, outcome_for_decision, outcome_for_response, shell_outcome};
pub use permission_prompt::{
    CallPromptError, CallPromptFailed, UnaskableCall, UnaskableCallError, interactive_permission_request,
    permission_outcome_asking,
};
pub use permission_state_action::{
    MutationSubject, PermissionStateAction, PermissionStateError, prepare_permission_state_action,
};
pub use presentation::ProgressLabelKind;
pub use process_tree::{CompletionDelivery, DeliverySummary, ProcessTree};
pub use proven_bindings::{
    command_runs_repository_programs, direct_git_push_branch, literal_shell_token, proven_bindings_for_action,
};
pub use provider_tool::{
    ProviderToolDescriptor, ProviderToolName, SplitError as ProviderToolSplitError, SplitHostDefinitions,
    UnknownProviderTool, UnknownProviderToolError, split_host_definitions,
};
pub use registry::{Registry, RegistryError};
pub use request_budget::search_worker_input_fits;
pub use resolved_admission::{HostSandboxDefault, ResolvedAdmission, ResolvedAdmissionError};
pub use result_commit::{CommitError, Token as ResultCommitToken};
pub use revalidation::{RevalidationError, revalidate_live_action, stale_authority_outcome};
pub use review_request::{
    COMMAND_ESCALATION, DYNAMIC_ESCALATION, ReviewSubject, ReviewSubjectError, ShellInputInspectionError,
    ShellInputReviewObserver, ShellInputReviewReceiver, TOOL_ESCALATION,
};
pub use run_command::{CommandHost, RunCommandError, command_permission_identity, run_command_context};
pub use skill_preparation::{
    BuiltSkillCatalog, PrepareSkillCallError, PreparedSkillBinding, PreparedSkillCatalog, PreparedSkills,
    SkillCallPreparation, SkillCallPreparer, SkillCatalogNotices, SkillLocations, SkillPreparationFailure,
    SkillPreparationFailureResult, may_prepare_skill_call, prepare_skill_call, prepare_skill_call_if_supported,
    prepare_skill_catalog, should_build_skill_catalog, skill_preparation_failure,
};
pub use stream_preview::{StreamPreview, StreamPreviewSnapshot};
pub use target_resolution::{
    live_authority_target, recoverable_existing_path_failure, resolution_failure_message, resolution_refuses_call,
};
pub use tool_admission::{CallAdmission, CallPermissionIdentity, RUN_COMMAND_TOOL};
pub use tool_args::{InvalidToolArguments, InvalidToolArgumentsError, ToolArguments, is_null_placeholder_text};
pub use tool_content::{ParseRichResultError, parse_rich_result};
pub use trace::{
    MAX_ARGUMENTS_BYTES, MAX_NAME_BYTES, MAX_RESULT_BYTES, TRACE_CAPACITY, ToolCallLifetimeStats, ToolCallOutcome,
    ToolCallTrace, TracedPayloads, TracedToolCall, withholds_payloads,
};
pub use vision_failure::{
    IMAGE_PREPARATION_FAILED_NOTICE, VisionPathCaptureError, VisionPathFailureResult, vision_path_failure,
    vision_path_image_preparation_failure, vision_path_preparation_failure,
};
pub use vision_path::{bound_to_vision_paths, vision_path_permission_label, vision_path_permission_targets};
pub use web_fetch_cache::{
    ArtifactPresence, ArtifactRef, ArtifactStoreUnreadable, ArtifactStoreUnreadableError, CacheLimits, CachedPage,
    DEFAULT_MAX_CONVERTED_BYTES, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_METADATA_BYTES, InsertError, TIME_TO_LIVE,
    WebFetchCache,
};
pub use web_fetch_content::{Classification, Kind, MAX_CONVERTED_CONTENT_BYTES};
pub use web_search_backends::{
    BACKEND_ENV, ConflictingDomainFilters, ConflictingDomainFiltersError, EXA_SEARCH, PARALLEL_SEARCH,
    PERPLEXITY_SEARCH, ProviderToolError, ProviderToolInput, UnknownSearchBackend, UnknownSearchBackendError,
    WEB_SEARCH_SYSTEM_PROMPT, default_backend_order, default_backend_policies, default_policy, exa_search,
    parallel_search, perplexity_search, preferred_backends_override, provider_tools, provider_tools_json,
    selected_backend, selected_tool_name,
};
pub use web_search_contract::{
    BackendCapabilities, BackendFeatureMode, ExecutionOutput, Output, Progress, ProviderRequest, ProviderResponse,
    Request, RequestedFilters, ResultItem, SearchBackendId, SearchBlock, SearchBudget, Source, TerminalIncomplete,
};
pub use web_search_hits::{
    UnreadableSearchResult, UnreadableSearchResultError, is_safe_citation_url, parse_search_hits,
};
pub use web_search_normalize::normalize_completion;
pub use web_search_policy::{BackendPolicy, WebSearchPolicy, has_admitted_backend};
pub use web_search_provider::{SearchProvider, SearchProviderError};
pub use web_search_runtime::{WebSearchError, WebSearchRuntime};
