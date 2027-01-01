//! What the user already decided, and what still has to be asked.
//!
//! Nothing here does I/O or asks a human. Deriving a target from a call that
//! names a path does need the filesystem, so [`target::TargetResolver`] is a
//! seam: [`ArgumentTargets`] handles what the arguments already contain, and a
//! resolver that can canonicalize workspace paths arrives with that layer.

#![forbid(unsafe_code)]

pub mod amendment;
pub mod approval;
pub mod approval_policy;
pub mod approval_prompt;
pub mod auto_review;
pub mod classification;
pub mod command_classification;
pub mod command_effect;
pub mod command_lex;
pub mod credential_path;
pub mod domain;
pub mod gate;
pub mod grant;
pub mod login_shell;
pub mod mode;
pub mod model_output;
pub mod mutation;
pub mod offer;
pub mod prior_tool_results;
pub mod projection;
pub mod prompt;
pub mod prompter;
pub mod request;
pub mod review_cache;
pub mod review_calls;
pub mod review_evidence;
pub mod review_prompt;
pub mod review_response;
pub mod root_context;
pub mod rule;
pub mod rule_match;
pub mod session_state;
pub mod shell_bootstrap;
pub mod shell_invocation;
pub mod shell_snapshot;
pub mod snapshot;
pub mod suggestion;
pub mod target;

pub use amendment::{AmendedChoice, Amendment};
pub use approval::{Action, AmendmentPolicy, ApprovalDecision, DraftEdit, Event, OfferedAnswers};
pub use approval_policy::{ApprovalContext, ApprovalDecisionPolicy, ApprovalOrigin, ApprovalPolicyDecision};
pub use approval_prompt::{ApprovalPrompt, Projection, RuleManagementRefused, RuleManagementRefusedError};
pub use auto_review::AutomaticReviewer;
pub use classification::{
    Decision, ProvenBindings, Rationale, ReviewOrigin, ReviewRequest, ReviewTurnContext, ReviewView, Risk, Verdict,
    select_review_view,
};
pub use command_classification::{
    Token, analysis_command_tail, base_command_token, command_requires_literal_pattern, is_env_assignment, next_token,
    skip_whitespace, terminal_exit_segment,
};
pub use domain::{DomainPattern, DomainPatternError};
pub use gate::RuleGate;
pub use grant::{BashTarget, SessionGrant, SessionGrants, grant_pattern_for};
pub use login_shell::{
    CommandShell, CommandShellSource, LoginShellError, ShellKind, fallback_login_shell, shell_environment,
    supported_login_shell,
};
pub use mode::{permission_mode_context, permission_mode_for_action};
pub use model_output::permission_denied_model_output;
pub use mutation::{FileTargetPolicy, FileTargetPreparer, authorize_prepared, evaluate_prepared, path_rule_decision};
pub use offer::{FileGrantOffer, FileGrantOfferError, structured_file_grant_offer};
pub use prior_tool_results::{
    MAX_PRIOR_TOOL_RESULT_CONTENT_BYTES, MAX_PRIOR_TOOL_RESULT_ENTRIES, MAX_PRIOR_TOOL_RESULT_EVIDENCE_BYTES,
    MAX_PRIOR_TOOL_RESULT_FIELD_BYTES, PriorToolResultEntry, PriorToolResults, assistant_boundary,
    select_prior_tool_results,
};
pub use projection::RuleProjection;
pub use prompt::{PromptAnswer, PromptResponse, TargetDisplay, YOLO_WARNING};
pub use prompter::{PromptFailed, PromptFailedError, Prompter};
pub use request::{
    FileApprovalRequest, MAX_EXPLANATION_BYTES, MAX_FILE_REQUEST_FOOTPRINT_BYTES, MAX_SUBAGENT_ORIGIN_BYTES,
    MAX_TOOL_ARGUMENTS_PREVIEW_BYTES, PermissionRequest, RequestError, RequestOrigin,
};
pub use review_cache::{
    CachedReviewOutcome, MAX_TURN_REVIEW_HOLDS, MAX_TURN_UNAVAILABLE_ATTEMPTS, PermissionActionId, ReviewHoldSource,
    TurnReviewCache, permission_action_id,
};
pub use review_evidence::{
    CURRENT_BRANCH_MAX_BYTES, MAX_ACTION_FIELD_BYTES, MAX_REVIEW_EVIDENCE_BYTES, SerializedEvidence, serialize_evidence,
};
pub use review_prompt::{
    MAX_CONTEXT_BYTES, REVIEW_DATA_MARKER, REVIEW_POLICY_TEMPLATE, build_review_instruction, contextual_root,
    validate_review_turn, write_xml_element_text,
};
pub use review_response::{
    FALLBACK_RATIONALE, HostDisposition, InvalidReason, ParseOutcome, TOOL_NAME as REVIEW_TOOL_NAME, decision_tool,
    host_disposition, parse_arguments, parse_completion, verdict_schema,
};
pub use root_context::{MAX_ROOT_USER_BYTES, RootContextError, RootUserContext};
pub use rule::{
    PermissionName, PermissionRule, PermissionRuleSet, RunRulesRefused, RunRulesRefusedError, WEB_FETCH_PERMISSION,
    WEB_SEARCH_PERMISSION, mutates_the_filesystem,
};
pub use rule_match::{RuleMatchPattern, rule_decision_for, rule_for};
pub use session_state::{
    ApplyOutcome, ApplyStatus, ConfirmedDecision, ConfirmedRuleEvent, DisplayIdentity, IdentityError,
    LEGACY_SCHEMA_VERSION, MAX_DISPLAY_IDENTITY_BYTES, MAX_IDENTITY_BYTES, MAX_RULES, MigrationError, RevokeRule,
    RuleId, RuleIdentity, RuleKey, RuleKind, SCHEMA_VERSION, SessionPermissions, SessionRule, SetRule, StateError,
    command_key_v2, migrate_v1_to_v2, validate_schema,
};
pub use shell_bootstrap::{
    BOOTSTRAP_FAILURE_STATUS, COMMAND_STARTED_EVENT, CONTROL_FLAG, SHELL_READY_EVENT, bootstrap_script, source_command,
};
pub use shell_invocation::{
    InvalidShell, InvalidShellError, Invocation, InvocationError, MAX_SHELL_PATH_BYTES, ShellSpec, captured_invocation,
    profile_shell, resolve as resolve_shell, shell_environment_for_spec, shell_word, terminal_command_invocation,
};
pub use snapshot::PermissionsSnapshot;
pub use suggestion::{GrantBreadth, PATH_ALWAYS_PERMISSIONS, suggested_file_mutation_grants, suggested_grants};
pub use target::{
    ArgumentTargets, CallTarget, CallTargets, RoleTarget, TargetError, TargetKind, TargetResolver, TargetRole,
    WorkspaceTargets, reaches_outside_the_workspace,
};
pub use trogonai_harness_contracts::RuleDecision;
pub use trogonai_harness_contracts::pattern;
pub use trogonai_harness_contracts::pattern::{DirectoryTreePattern, GlobPattern};
pub use trogonai_harness_text::InsertOutcome;
