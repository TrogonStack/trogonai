#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! The contracts that keep the crate graph acyclic.
//!
//! Rust crates cannot be cyclic, so every shared type and every inverted
//! dependency lands here. Implementation crates depend on this crate and on each
//! other only in one direction; `trogonai-harness-core` sits on top and wires the registries.
//!
//! This crate holds contracts only. It has no logic beyond trivial constructors,
//! and it stays free of `std::fs`, `std::process`, and any HTTP client.

#![forbid(unsafe_code)]

pub mod command;
pub mod context;
pub mod execution_policy;
pub mod failure;
mod file_change;
pub mod gateway;
pub mod hook;
pub mod host_tool_policy;
pub mod language_script;
pub mod mutation;
pub mod pattern;
pub mod permission;
mod permission_mode;
mod permission_name;
pub mod presentation;
pub mod provider;
pub mod read_tool_result;
pub mod reads;
pub mod response_language;
pub mod review;
mod rule_decision;
pub mod schema;
mod script_command;
pub mod session;
pub mod tool;
mod tool_spec;

pub use command::{
    CapturedCommandHost, CommandEnvironment, CommandIdentity, ShellProfile, command_from_permission_identity,
    is_captured_command_call, is_explicit_permission_identity,
};
pub use context::{ApplicableTarget, EMPTY_CONTEXT_PROVIDER_ID};
pub use execution_policy::{
    ExecutionAdmission, ExecutionPolicy, ExecutionPolicyDisposition, ExecutionPolicyError, ExecutionTerminal,
    InvalidOperationIdError, MAX_OPERATION_ID_BYTES, OperationId,
};
pub use failure::{
    Detail, DetailValue, EXECUTION_FAILED_TYPE, ExecutionFailure, FieldConflict, FieldCorrection, FieldCorrectionView,
    INVALID_ACTION_FIELDS_CODE, MCP_AUTHORITY_CHANGED, MCP_INPUT_TIMED_OUT, PERMISSION_DENIED_TYPE, PermissionDenied,
    REVIEW_HELD_TYPE, ReviewCause, ReviewHeld, ReviewHeldReason, ToolOutputClassification, ToolPermissionDenialReason,
    denial_reason, execution_error_message, execution_error_suggestion, is_access_denied, is_execution_failure,
    is_failure, is_permission_denied, is_review_held, permission_denial_reason,
};
pub use file_change::{ChangedPaths, FileChangeKind};
pub use gateway::{ProviderReplayError, reasoning_wire_value, select_replay_parts};
pub use hook::{
    AttentionKind, AttentionRequiredHandler, AttentionRequiredInput, CONTINUATION_PREFIX, DuplicateHandlerName,
    DuplicateHandlerNameError, HandlerError, HandlerName, Hook, HookKind, InvalidHandlerName, InvalidHandlerNameError,
    Invocation, MAX_HANDLER_NAME_BYTES, MAX_HOOK_ARGUMENTS_JSON_BYTES, MAX_HOOK_CONTEXT_BYTES,
    MAX_HOOK_INSTRUCTIONS_BYTES, MAX_HOOK_REASON_BYTES, MutationDispatchError, PostTurnEndHandler, PostTurnEndInput,
    PreToolUseAction, PreToolUseHandler, PreToolUseInput, PrepareRequestAction, PrepareRequestHandler,
    PrepareRequestInput, Scope, ScopeKind, SessionEndHandler, SessionEndInput, SessionStartHandler, SessionStartInput,
    StopAction, StopHandler, StopInput, TurnStartHandler, TurnStartInput, continuation_message, join_visible_segments,
};
pub use host_tool_policy::{
    HostToolConcurrency, HostToolEffect, HostToolExecutionPolicy, HostToolReplayPolicy,
    InvalidHostToolExecutionPolicyError, InvalidToolConcurrencyCapacityError, ToolConcurrencyCapacity,
};
pub use language_script::{
    Profile as LanguageProfile, ProsePair, Script as WritingScript, profile, profile_bytes, profile_non_latin_prose,
    profile_non_latin_prose_bytes, profile_prose, profile_prose_bytes, profile_prose_pair, profile_prose_pair_bytes,
};
pub use mutation::{
    EvaluatedPermissionTarget, FileApprovalIntent, FileApprovalScope, FileIdentity, FileKind, FileMutation,
    FileMutationTargets, FileTargetDisposition, MAX_EXTERNAL_SCOPE_TAIL_BYTES, MAX_FILE_TARGET_COMPONENTS,
    MAX_FILE_TARGET_PROOF_BYTES, MutationApprover, MutationInput, MutationKind, MutationOperation, PathSpan,
    PermissionTargetKind, PermissionTargetShape, PolicyEvaluatedFileTargets, Preimage, ProofError, ResolutionError,
    ResolutionFailure, ResolvedFileMutationTargets, ResolvedPermissionTarget, TextReplacement, TraversalAnchor,
    TraversalDirectory, TraversalScope, TraversalState, is_mutation_tool, proof_charge, result_is_noop,
};
pub use pattern::{DirectoryTreePattern, GlobPattern};
pub use permission::{
    AllowAll, DenialReason, DenyingRule, PermissionAction, PermissionDecision, PermissionGate, PermissionMode,
    PermissionName, PermissionSubject, RuleDecision, SessionGrant, ToolAdvertisement,
};
pub use presentation::{CallPresentation, LabelArgKind};
pub use provider::{
    AttemptOwner, Delivery, DynamicFunctionTool, EventStream, InvalidProviderPromptError, NetworkFailure,
    NetworkFailureCause, ProviderAdmission, ProviderAdmissionError, ProviderError, ProviderRequest, RequestData,
    RequestOptions, StreamEvent, StreamProvider, StructuredResponseFormat, ToolChoice, ToolSelection, TurnOutcome,
    UnknownToolChoiceError, VerifiedAttachments, VerifiedImages, VisionMode, validate_prompt_lanes,
};
pub use read_tool_result::{
    EMPTY_HANDLE, HandleNormalization, READ_TOOL_RESULT_RISK, classify_handle_normalization, is_image_result_handle,
    normalize_admitted_handle,
};
pub use reads::{ReadRecord, ReadTracker};
pub use response_language::{
    Decision as ResponseLanguageDecision, DecisionInput as ResponseLanguageInput, Evidence as ResponseLanguageEvidence,
    Script as ResponseLanguageScript, decide, evidence, evidence_bytes, infer_expectation,
};
pub use review::{MAX_RATIONALE_BYTES, Rationale, RationaleError, Risk};
pub use schema::{
    DESCRIPTION_MAX_BYTES, Fields, JsonType, Nullability, ObjectSchema, Property, PropertyValue, TRUNCATION_MARKER,
    capped_description, capped_schema_descriptions, is_single_required_object_union_field,
};
pub use script_command::{
    CommandEnding, CommandRun, DEFAULT_SCRIPT_COMMAND_TIMEOUT, MAX_SCRIPT_COMMAND_TIMEOUT, ScriptCommand,
};
pub use session::{SessionRecord, SessionStore, SessionStoreError};
pub use tool::{
    AdmittedToolInvocation, ApprovalPolicy, CommandCompatibility, FileMutationTool, FileRead, ModelContentKind,
    ObservedEntry, PermissionTarget, RetainedContents, RetainedFileMutation, RetainedMutation, ScriptCommands,
    SelectedDynamicTool, TargetEntries, TargetEntryKind, Tool, ToolContext, ToolDeadline, ToolError, ToolObservations,
    ToolOutcome, ToolResultError, ToolResultFailure, ToolResultStore, ToolRisk, ToolSpec, TurnEnding,
};
pub use trogonai_harness_types::ReadCoverage;
