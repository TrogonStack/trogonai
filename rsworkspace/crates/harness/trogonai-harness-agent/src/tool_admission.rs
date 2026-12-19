//! What the turn decides about a call before anything runs it.
//!
//! Asking about a call is also here, as the account the turn keeps of having
//! asked. Who is asked is not: a request arrives as a future the caller already
//! holds, so nothing here needs the runtime's dependency object to say what was
//! wanted and what came back.
//!
//! Propagating a grant is here too, for the same reason: what the turn keeps
//! after somebody answers is memory about calls it has already seen.

use std::future::Future;
use std::path::Path;

use trogonai_harness_contracts::failure::FieldCorrection;
use trogonai_harness_contracts::{DenialReason, PermissionMode, ScopeKind};
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::trace_event;
use trogonai_harness_permissions::grant::{SessionGrant, SessionGrants};
use trogonai_harness_permissions::suggestion::{GrantBreadth, suggested_grants};
use trogonai_harness_permissions::target::TargetError;
use trogonai_harness_tooling::Registry;
use trogonai_harness_tooling::command_admission::{
    CommandExecutionAuthority, HumanApprovalProvenance, PermissionOutcome, ShellAuthorizationSource,
    ToolExecutionAuthority,
};
use trogonai_harness_tooling::mutation_call::FileMutationActionIdentity;
use trogonai_harness_tooling::target_resolution::resolution_failure_message;
use trogonai_harness_tooling::tool_admission::CallPermissionIdentity;
use trogonai_harness_types::ToolName;
use trogonai_harness_types::chat::{ArgumentIntegrity, Message, ToolCall};
use trogonai_harness_types::path::path_inside;
use trogonai_harness_types::persisted_result::PersistedToolStatus;
use trogonai_harness_types::{Disposition, IdentityField, ProviderCompletion, ProviderResultFault, ToolAdmission};

use crate::finalization::PromptOutcome;
use crate::provider_calls::has_tool_result;
use crate::script_refusal::ScriptRefusal;
use sha2::{Digest, Sha256};
use trogonai_harness_workspace::ResolveError;

use crate::runtime_deps::{
    GrantPropagation, ToolAvailability, ToolCallValidation, ToolCallValidator, ToolInquiryFailedError,
};
use crate::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};

pub(crate) use crate::constants::SANDBOX_PERMISSION;
use crate::constants::{
    BASH_PERMISSION, IDENTICAL_FAILURE_ESCALATION, MAX_CONSECUTIVE_MALFORMED_ARGUMENT_BATCHES, PERMISSION_TRACE_SCOPE,
    REFUSED_SHAPE_LIMIT, REPEATED_DYNAMIC_MCP_FAILURE, VISION_TOOL_NAME,
};

/// What one rejected terminal call is remembered as.
///
/// The correction body is hashed rather than kept, because it is remembered for
/// the length of a turn and the model can produce an arbitrarily long one.
type CorrectionDigest = [u8; 32];

/// What a correction the model just produced means for the batch it arrived in.
///
/// The two answers are independent: a correction already seen in this batch
/// does not need recording again, and a correction seen in the batch before is
/// the model repeating itself whether or not this batch has seen it yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DigestDecision {
    /// Whether this batch has yet to record the correction.
    append_current: bool,
    /// Whether the batch before already had it.
    repeated: bool,
}

impl DigestDecision {
    /// What to make of `digest` given what the two batches hold.
    fn of(previous: &[CorrectionDigest], current: &[CorrectionDigest], digest: CorrectionDigest) -> Self {
        Self {
            append_current: !current.contains(&digest),
            repeated: previous.contains(&digest),
        }
    }
}

/// What the model repeated after being told it was wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatedValidation {
    /// A `terminal` call drew the same correction as in the batch before.
    TerminalCorrection,
    /// A code-mode program made a call refused for what it asked, shaped like
    /// one refused in the batch before.
    ScriptCall,
}

/// Whether the model is fixing its terminal calls or repeating the same mistake.
///
/// A model that gets the shape of a `terminal` call wrong is told exactly which
/// fields were wrong, and it usually corrects them. One that produces the same
/// correction two batches running is not correcting anything, and left alone it
/// will spend the whole turn saying it again.
///
/// A call a code-mode program makes is held to the same rule: the program's
/// calls never reach the transcript as calls of their own, so a model that
/// keeps writing a program around the same invalid call would otherwise never
/// be stopped.
///
/// Two batches rather than one because a batch runs several calls at once: the
/// same mistake made twice in parallel is one mistake the model has not been
/// told about yet, while the same mistake made in the batch after being told is
/// the model ignoring what it was told.
#[derive(Debug, Default)]
pub struct TerminalValidationRetryState {
    /// The corrections the batch before produced.
    previous: Vec<CorrectionDigest>,
    /// The corrections this batch has produced.
    current: Vec<CorrectionDigest>,
    /// The first thing in this batch that repeated the batch before.
    repeated: Option<RepeatedValidation>,
}

impl TerminalValidationRetryState {
    /// A turn that has seen nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            previous: Vec::new(),
            current: Vec::new(),
            repeated: None,
        }
    }

    /// Starts a batch, keeping what the batch before produced.
    pub fn begin_batch(&mut self) {
        self.current.clear();
        self.repeated = None;
    }

    /// Records what one finished call said, when it said a correction.
    pub fn observe(&mut self, call: &ToolCall, model_output: &str) {
        if call.name.as_str() != "terminal" {
            return;
        }
        if FieldCorrection::inspect(model_output).is_none() {
            return;
        }

        let digest: CorrectionDigest = Sha256::digest(model_output.as_bytes()).into();
        self.remember(digest, RepeatedValidation::TerminalCorrection);
    }

    /// Records a call a code-mode program made that its tool refused for its
    /// arguments.
    pub fn observe_script_refusal(&mut self, refusal: &ScriptRefusal) {
        self.remember(refusal.digest(), RepeatedValidation::ScriptCall);
    }

    /// Records one mistake this batch made, noting when it repeats the batch
    /// before.
    fn remember(&mut self, digest: CorrectionDigest, kind: RepeatedValidation) {
        let decision = DigestDecision::of(&self.previous, &self.current, digest);
        if decision.append_current {
            self.current.push(digest);
        }
        if decision.repeated {
            self.repeated.get_or_insert(kind);
        }
    }

    /// What this batch repeated, when the turn should stop on it, and rolls
    /// this batch into the last one otherwise.
    ///
    /// A turn that stops leaves the state as it is, because there is no batch
    /// after it to compare against.
    pub fn finish_batch(&mut self) -> Option<RepeatedValidation> {
        if let Some(repeated) = self.repeated {
            return Some(repeated);
        }
        std::mem::swap(&mut self.previous, &mut self.current);
        self.current.clear();
        None
    }
}

/// Whether the model is repeating the same shell failure or learning from it.
///
/// A shell call that fails with the same arguments twice in parallel is one
/// failure the model has not been told about yet; the same failure in the batch
/// after being told is the model ignoring what it was told.
#[derive(Debug, Default)]
pub struct ShellExecutionFailureRetryState {
    /// The failures the batch before produced.
    previous: Vec<CorrectionDigest>,
    /// The failures this batch has produced.
    current: Vec<CorrectionDigest>,
    /// Whether something in this batch repeated the batch before.
    stop_after_batch: bool,
}

impl ShellExecutionFailureRetryState {
    /// A turn that has seen nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            previous: Vec::new(),
            current: Vec::new(),
            stop_after_batch: false,
        }
    }

    /// Starts a batch, keeping what the batch before produced.
    pub fn begin_batch(&mut self) {
        self.current.clear();
        self.stop_after_batch = false;
    }

    /// Records one finished shell call, when it failed.
    pub fn observe(&mut self, call: &ToolCall, execution: &ToolExecutionResult) {
        if !trogonai_harness_types::command_tool::is_shell_tool(call.name.as_str())
            || execution.status != ToolExecutionStatus::Failure
        {
            return;
        }

        let digest = shell_execution_failure_digest(&call.arguments_json);
        let decision = DigestDecision::of(&self.previous, &self.current, digest);
        if decision.append_current {
            self.current.push(digest);
        }
        self.stop_after_batch = self.stop_after_batch || decision.repeated;
    }

    /// Whether the turn should stop, and rolls this batch into the last one.
    pub fn finish_batch(&mut self) -> bool {
        if self.stop_after_batch {
            return true;
        }
        std::mem::swap(&mut self.previous, &mut self.current);
        self.current.clear();
        false
    }
}

/// Whether a batch of calls nobody could read should end the turn.
///
/// Three batches in a row where every call had unreadable arguments means the
/// model is not sending objects at all, and letting it continue would spend the
/// turn on refusals nobody can act on.
#[derive(Debug, Default)]
pub struct MalformedArgumentsRetryState {
    consecutive_malformed_batches: usize,
    current_call_count: usize,
    current_malformed_count: usize,
}

impl MalformedArgumentsRetryState {
    /// A turn nobody has sent malformed batches in yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            consecutive_malformed_batches: 0,
            current_call_count: 0,
            current_malformed_count: 0,
        }
    }

    /// Starts counting this batch afresh.
    pub fn begin_batch(&mut self) {
        self.current_call_count = 0;
        self.current_malformed_count = 0;
    }

    /// Records one call the batch is about to refuse for its shape.
    pub fn observe(&mut self, call: &ToolCall) {
        self.current_call_count += 1;
        if call.argument_integrity() == ArgumentIntegrity::Valid {
            return;
        }
        self.current_malformed_count += 1;
    }

    /// Whether the turn should stop, and updates the consecutive counter.
    pub fn finish_batch(&mut self) -> bool {
        let all_malformed = self.current_call_count > 0 && self.current_call_count == self.current_malformed_count;
        if !all_malformed {
            self.consecutive_malformed_batches = 0;
            return false;
        }
        if self.consecutive_malformed_batches < MAX_CONSECUTIVE_MALFORMED_ARGUMENT_BATCHES {
            self.consecutive_malformed_batches += 1;
        }
        self.consecutive_malformed_batches == MAX_CONSECUTIVE_MALFORMED_ARGUMENT_BATCHES
    }
}

/// Turn-scoped tracker for the same tool call failing repeatedly.
///
/// Batch-scoped retry states cannot see degenerate loops that alternate
/// single-call steps, so repeat detection for content failures lives here.
#[derive(Debug, Default)]
pub struct IdenticalFailureEscalationState {
    counts: Vec<IdenticalFailureCount>,
    rule_refusals: Vec<(String, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IdenticalFailureCount {
    digest: CorrectionDigest,
    count: u32,
}

impl IdenticalFailureEscalationState {
    /// Records a failed execution and returns how many times this exact call has
    /// failed this turn, including the current one.
    pub fn observe(&mut self, call: &ToolCall, failed: bool) -> u32 {
        if call.provider_result().is_some() || !failed {
            return 0;
        }
        let digest = identical_failure_digest(call);
        for item in &mut self.counts {
            if item.digest == digest {
                item.count += 1;
                return item.count;
            }
        }
        self.counts.push(IdenticalFailureCount { digest, count: 1 });
        1
    }

    /// Records one refusal by the stored rule `rule` and returns how many calls
    /// it has refused this turn, including this one.
    ///
    /// Kept per rule rather than per call, because the calls a model tries after
    /// a refusal differ in their arguments and are refused by the same rule.
    pub fn observe_rule_refusal(&mut self, rule: &str) -> u32 {
        if let Some((_, count)) = self.rule_refusals.iter_mut().find(|(seen, _)| seen == rule) {
            *count += 1;
            return *count;
        }
        self.rule_refusals.push((rule.to_owned(), 1));
        1
    }
}

/// The body a refused call answers the model with.
///
/// A refusal by a stored rule is counted against that rule for the turn, so a
/// model trying variations of a call the same rule keeps refusing is told so.
#[must_use]
pub fn denied_output(
    call: &ToolCall,
    denial: trogonai_harness_contracts::DenialReason,
    rule: Option<trogonai_harness_contracts::DenyingRule>,
    escalation: &mut IdenticalFailureEscalationState,
) -> String {
    let refusals = rule
        .as_ref()
        .map_or(0, |rule| escalation.observe_rule_refusal(rule.rule()));
    trogonai_harness_contracts::PermissionDenied::new(call.name.clone(), denial)
        .with_rule(rule)
        .with_refusals_this_turn(refusals)
        .to_json()
}

/// Appends escalation guidance to a repeated identical failure's model-visible output.
#[must_use]
pub fn append_identical_failure_escalation(model_output: &str, failure_count: u32) -> String {
    format!(
        "{model_output}{IDENTICAL_FAILURE_ESCALATION}{failure_count} times this turn with the same arguments. Do not retry it unchanged."
    )
}

/// The output [`append_identical_failure_escalation`] was given, or all of `content` when it
/// carries no escalation.
#[must_use]
pub fn without_identical_failure_escalation(content: &str) -> &str {
    content
        .rsplit_once(IDENTICAL_FAILURE_ESCALATION)
        .map_or(content, |(model_output, _)| model_output)
}

fn identical_failure_digest(call: &ToolCall) -> CorrectionDigest {
    let mut hasher = Sha256::new();
    hasher.update(b"trogonai.identical-failure.v1\x00");
    hasher.update(call.name.as_str().as_bytes());
    hasher.update(b"\x00");
    hasher.update(call.arguments_json.as_bytes());
    hasher.finalize().into()
}

fn shell_execution_failure_digest(arguments_json: &str) -> CorrectionDigest {
    let mut hasher = Sha256::new();
    hasher.update(b"trogonai.shell-execution-failure.v1\x00");
    hasher.update(arguments_json.as_bytes());
    hasher.finalize().into()
}

/// The file changes a person refused during this turn.
///
/// A person who says no to writing a file has answered about the change, not
/// about the call: the model can ask again under a new call id, and without
/// this it would be asked about the identical change again. The identity is
/// the canonical path and the content, so a genuinely different change to the
/// same file is still a new question.
#[derive(Debug, Default)]
pub struct TurnFileMutationDenials {
    /// The changes already refused, in the order they were refused.
    identities: Vec<FileMutationActionIdentity>,
}

impl TurnFileMutationDenials {
    /// A turn nobody has refused anything in.
    #[must_use]
    pub const fn new() -> Self {
        Self { identities: Vec::new() }
    }

    /// Remembers a refusal, when it was a person who made it.
    ///
    /// A rule that refuses will refuse the next call the same way on its own,
    /// and an automatic reviewer is allowed to change its mind. Only a person's
    /// no is remembered, because only a person would have to repeat it.
    pub fn remember_human_denial(&mut self, identity: FileMutationActionIdentity, outcome: &PermissionOutcome<'_>) {
        let PermissionOutcome::Refused {
            denial: DenialReason::UserDenied,
            ..
        } = outcome
        else {
            return;
        };
        if self.preserved_outcome(identity).is_some() {
            return;
        }
        self.identities.push(identity);
    }

    /// The refusal a person already gave for this change, if they gave one.
    #[must_use]
    pub fn preserved_outcome<'mutation>(
        &self,
        identity: FileMutationActionIdentity,
    ) -> Option<PermissionOutcome<'mutation>> {
        self.identities
            .contains(&identity)
            .then(|| PermissionOutcome::refused(DenialReason::UserDenied))
    }
}

/// Whether a call's row waits until the permission answer is in.
///
/// A row that opens before the prompt puts a spinner behind the question a
/// person is being asked, and for these tools the prompt is where the call
/// actually begins. A change to a file is one of them because its tool
/// declares it, whatever the tool is called.
#[must_use]
pub fn defer_visible_lifecycle_until_after_permission(registry: &Registry, tool_name: &ToolName) -> bool {
    tool_name.as_str() == "web_fetch" || registry.declares_file_mutation(tool_name)
}

/// Whether a command's row waits so the automatic approval can be shown first.
///
/// Only on an interactive surface and only in auto mode, because that is the
/// only combination where a notice about an approval nobody was asked for is
/// written at all.
#[must_use]
pub fn defer_captured_command_lifecycle_for_auto_permission_notice(
    registry: &Registry,
    call_name: &ToolName,
    arguments: &serde_json::Value,
    permission_mode: PermissionMode,
    scope: ScopeKind,
) -> bool {
    scope == ScopeKind::Interactive
        && permission_mode == PermissionMode::Auto
        && registry
            .get(call_name)
            .is_some_and(|tool| tool.uses_command_authority(arguments))
}

/// The authority a call was admitted under is not the shape the call needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a call was admitted under an authority its own shape cannot use")]
pub struct AuthorityMismatchError {
    /// The shape the call needed.
    pub required: RequiredAuthority,
}

/// Former name of [`AuthorityMismatchError`].
pub type AuthorityMismatch = AuthorityMismatchError;

/// What shape of execution authority a call must come back with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequiredAuthority {
    /// A shell request, which is only ever admitted as a command.
    Command,
    /// A change to a file, which carries the proof its targets were evaluated.
    FileMutation,
    /// A look at images, which carries the paths it may read only when it reads by path.
    Vision,
    /// Anything else, which needs nothing re-checked.
    Ordinary,
}

impl RequiredAuthority {
    /// What shape of authority a call must be admitted under.
    #[must_use]
    pub fn of(call_name: &ToolName, uses_command_authority: bool, is_file_mutation: bool) -> Self {
        if uses_command_authority {
            return Self::Command;
        }
        if is_file_mutation {
            return Self::FileMutation;
        }
        if call_name.as_str() == VISION_TOOL_NAME {
            return Self::Vision;
        }
        Self::Ordinary
    }

    /// Whether an admitted authority is a shape this call can act under.
    #[must_use]
    pub const fn accepts(self, authority: &ToolExecutionAuthority<'_>) -> bool {
        match self {
            Self::Command => matches!(authority, ToolExecutionAuthority::RunCommand(_)),
            Self::FileMutation => matches!(authority, ToolExecutionAuthority::FileMutation(_)),
            Self::Vision => matches!(
                authority,
                ToolExecutionAuthority::Ordinary | ToolExecutionAuthority::VisionPaths(_)
            ),
            Self::Ordinary => matches!(
                authority,
                ToolExecutionAuthority::Ordinary | ToolExecutionAuthority::ScopedRead(_)
            ),
        }
    }

    /// Reads the authority the call came back with as one the call can use.
    ///
    /// # Errors
    ///
    /// Fails when the admitted authority is not a shape this call can act under.
    pub const fn check(self, authority: &ToolExecutionAuthority<'_>) -> Result<(), AuthorityMismatchError> {
        if self.accepts(authority) {
            Ok(())
        } else {
            Err(AuthorityMismatchError { required: self })
        }
    }
}

/// Whether a call's row opens before anything has been decided about it.
#[must_use]
pub fn tool_row_opens_now(
    registry: &Registry,
    call_name: &ToolName,
    arguments: &serde_json::Value,
    permission_mode: PermissionMode,
    scope: ScopeKind,
) -> bool {
    !defer_visible_lifecycle_until_after_permission(registry, call_name)
        && !defer_captured_command_lifecycle_for_auto_permission_notice(
            registry,
            call_name,
            arguments,
            permission_mode,
            scope,
        )
}

/// What a person is shown in the status column of a call nobody allowed.
#[must_use]
pub const fn permission_denied_status_label(reason: DenialReason) -> &'static str {
    match reason {
        DenialReason::UserDenied | DenialReason::PolicyDenied => "Denied",
        DenialReason::AutoDenied => "Denied by auto agent",
        DenialReason::PermissionRequired => "Permission required",
    }
}

/// What a permission answer means for a call in a group that runs at once.
///
/// A group is admitted only when every call in it can be run without stopping,
/// so the answers that a single call would handle by branching into its own
/// path are named here instead and handled once by the group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupedCallVerdict {
    /// The tool refused before permission was ever the question, saying this.
    Preflight(String),
    /// A rule or a person refused the call.
    Denied(DenialReason),
    /// The call runs.
    Runs {
        /// Whether a person allowed every later call like this one, so the
        /// grant is recorded before the call runs rather than after.
        records_grant: bool,
    },
    /// The call was admitted under an authority a group cannot honour.
    ///
    /// Everything but the ordinary authority is re-checked at the moment of
    /// running, against state the other calls in the group are also changing.
    /// A group is never admitted with one in it, so reaching this is the runtime
    /// contradicting itself rather than anything the model or the person did.
    Ungroupable,
}

impl GroupedCallVerdict {
    /// What one call in a group does about the answer permission gave it.
    #[must_use]
    pub fn of(outcome: &PermissionOutcome<'_>) -> Self {
        match outcome {
            PermissionOutcome::Refused {
                tool_failure: Some(failure),
                ..
            } => Self::Preflight(failure.clone()),
            PermissionOutcome::Refused { denial, .. } => Self::Denied(*denial),
            PermissionOutcome::Admitted {
                authority: ToolExecutionAuthority::Ordinary,
                human_approval,
                ..
            } => Self::Runs {
                records_grant: *human_approval == HumanApprovalProvenance::Always,
            },
            PermissionOutcome::Admitted { .. } => Self::Ungroupable,
        }
    }

    /// What a person is shown in the status column, when the call was refused.
    #[must_use]
    pub const fn status_label(&self) -> Option<&'static str> {
        match self {
            Self::Denied(reason) => Some(permission_denied_status_label(*reason)),
            Self::Preflight(_) | Self::Runs { .. } | Self::Ungroupable => None,
        }
    }
}

/// Which of the questions asked before a call runs refused it.
///
/// They are one thing here, because the only answers that differ are the ones this carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequentialRejection {
    /// The model has already failed this dynamic call twice the same way.
    RepeatedMcpFailure,
    /// The tool refused the arguments it was handed.
    ValidationFailure,
    /// The tool the call names is not there to run.
    AvailabilityFailure,
    /// Deciding whether the call may run failed before anybody was asked.
    PermissionPreflightFailure,
}

impl SequentialRejection {
    /// The name this refusal is traced under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::RepeatedMcpFailure => "repeated_mcp_failure",
            Self::ValidationFailure => "validation_failure",
            Self::AvailabilityFailure => "availability_failure",
            Self::PermissionPreflightFailure => "permission_preflight_failure",
        }
    }

    /// What a person is told beside the row, when the refusal says anything.
    #[must_use]
    pub const fn status_detail(self) -> Option<&'static str> {
        match self {
            Self::PermissionPreflightFailure => Some("preflight failed"),
            Self::RepeatedMcpFailure | Self::ValidationFailure | Self::AvailabilityFailure => None,
        }
    }

    /// Whether a call refused this way counts towards a repeated refusal.
    ///
    /// Only the tool's own reading of the arguments does: a call refused
    /// because its tool is missing says nothing about the arguments, so
    /// re-sending them is not the model repeating itself.
    #[must_use]
    pub const fn observes_validation(self) -> bool {
        matches!(self, Self::ValidationFailure)
    }
}

/// Refuses a dynamic MCP call the model has already failed twice the same way.
///
/// Only dynamic tools, because a builtin that fails twice is failing for a
/// reason the model can read; a tool the server advertised may not exist in the
/// shape the model thinks it does, and there is nothing in the failure to tell
/// it so. Left alone the model spends the turn re-sending the same arguments.
#[must_use]
pub fn repeated_dynamic_mcp_failure(
    current_turn_messages: &[Message],
    call: &ToolCall,
    advertised_dynamic_tool_names: &[ToolName],
) -> Option<ToolExecutionResult> {
    if !advertised_dynamic_tool_names.contains(&call.name) {
        return None;
    }
    if !has_two_equivalent_dynamic_mcp_failures(current_turn_messages, call) {
        return None;
    }
    Some(ToolExecutionResult::failure(REPEATED_DYNAMIC_MCP_FAILURE))
}

/// Whether this turn already holds two equivalent failures of the same call.
///
/// Walks the turn backwards one assistant batch at a time. A batch that ran the
/// call and did anything other than fail it the same way ends the search, and so
/// does a successful `mcp_select_tool`: the model reselecting a tool is the
/// model changing its mind, which is exactly what the refusal is asking for.
fn has_two_equivalent_dynamic_mcp_failures(messages: &[Message], current_call: &ToolCall) -> bool {
    let mut matching_failures = 0usize;
    let mut batch_end = messages.len();
    while batch_end > 0 {
        let Some(assistant_index) = messages[..batch_end]
            .iter()
            .rposition(|message| matches!(message, Message::Assistant { .. }))
        else {
            return false;
        };
        let Message::Assistant { tool_calls, .. } = &messages[assistant_index] else {
            return false;
        };
        let results = &messages[assistant_index + 1..batch_end];

        let mut completed_calls = 0usize;
        let mut matching_in_batch = 0usize;
        let mut target_completed = false;
        for prior_call in tool_calls {
            let Some(status) = completed_result_status(results, prior_call) else {
                continue;
            };
            completed_calls += 1;
            if prior_call.name.as_str() == "mcp_select_tool" && status.succeeded() {
                return false;
            }
            if prior_call.name != current_call.name {
                continue;
            }
            target_completed = true;
            if status.succeeded()
                || !same_top_level_argument_shape(&prior_call.arguments_json, &current_call.arguments_json)
            {
                return false;
            }
            matching_in_batch += 1;
        }
        if target_completed {
            matching_failures += matching_in_batch;
            if matching_failures >= REFUSED_SHAPE_LIMIT {
                return true;
            }
        } else if completed_calls > 0 {
            return false;
        }
        batch_end = assistant_index;
    }
    false
}

/// How one call in a batch ended, when exactly one result answered it.
///
/// Two results under the same call id, or a result filed under a different
/// tool name, mean the batch is not one this can read: the call is treated as
/// unanswered rather than guessed at.
fn completed_result_status(messages: &[Message], call: &ToolCall) -> Option<PersistedToolStatus> {
    let mut matched = None;
    for message in messages {
        let Message::ToolResult {
            tool_call_id,
            tool_name,
            status,
            ..
        } = message
        else {
            continue;
        };
        if *tool_call_id != call.id {
            continue;
        }
        if matched.is_some() || *tool_name != call.name {
            return None;
        }
        matched = Some(PersistedToolStatus::from(*status));
    }
    matched
}

/// Whether two argument bodies are the same shape at the top level.
///
/// Only the top level, and only the shape: a model that changes a placeholder
/// string to another placeholder string has changed nothing about why the call
/// failed, while one that adds a field or changes a field's type has.
pub(crate) fn same_top_level_argument_shape(left_json: &str, right_json: &str) -> bool {
    top_level_argument_shape(left_json) == top_level_argument_shape(right_json)
}

/// The shape of a call's arguments at the top level, which two calls share
/// when [`same_top_level_argument_shape`] says they do.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ArgumentShape {
    /// The arguments were never JSON.
    Unreadable,
    /// A JSON value other than an object, by its kind.
    Value(&'static str),
    /// An object, as each field's name and the kind of JSON it holds, in name order.
    Object(Vec<(String, &'static str)>),
}

/// The top-level shape of `arguments_json`.
pub(crate) fn top_level_argument_shape(arguments_json: &str) -> ArgumentShape {
    match serde_json::from_str::<serde_json::Value>(arguments_json) {
        Err(_) => ArgumentShape::Unreadable,
        Ok(serde_json::Value::Object(fields)) => {
            let mut named: Vec<(String, &'static str)> = fields
                .iter()
                .map(|(name, value)| (name.clone(), json_kind(value)))
                .collect();
            named.sort_unstable();
            ArgumentShape::Object(named)
        }
        Ok(value) => ArgumentShape::Value(json_kind(&value)),
    }
}

/// The kind of JSON `value` is, whatever it holds.
const fn json_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Where a call's target lies, as a permission trace names it.
///
/// The other two say the question does not apply, so they are named for what they mean rather
/// than left as bare strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetClass {
    /// The target is a path outside the workspace.
    Outside,
    /// The target is a path inside it.
    Inside,
    /// The target is not a path at all.
    NotPath,
    /// The target could not be worked out.
    Unknown,
}

impl TargetClass {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Outside => "true",
            Self::Inside => "false",
            Self::NotPath => "not_path",
            Self::Unknown => "unknown",
        }
    }
}

/// Where a call's target lies, for the trace that says so.
///
/// The caller has already resolved the target, or failed to, and hands over whichever it got:
/// deciding this takes a filesystem, and nothing here reaches for one. A tool that declares a
/// file mutation never has one, because resolving it is refused with
/// [`TargetError::TypedMutationRequired`], so its class is unknown.
#[must_use]
pub fn classify_permission_target(target: Result<&str, &TargetError>, workspace_root: &Path) -> TargetClass {
    let target = match target {
        Ok(target) => target,
        Err(TargetError::Resolve(ResolveError::PathOutsideWorkspace(_))) => {
            return TargetClass::Outside;
        }
        Err(_) => return TargetClass::Unknown,
    };
    let path = target.split_once("::").map_or(target, |(head, _)| head);
    let path = Path::new(path);
    if !path.is_absolute() {
        return TargetClass::NotPath;
    }
    if path_inside(workspace_root, path) {
        TargetClass::Inside
    } else {
        TargetClass::Outside
    }
}

/// What a decision is credited to, in the line that records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionOutcomeSource {
    /// The tool could not say what it would do.
    ToolFailure,
    /// The call was refused.
    Denied,
    /// A command was admitted for its planned pipeline and no shell.
    DirectOnly,
    /// A command was admitted for a shell, on this authority.
    Shell(ShellAuthorizationSource),
    /// A file mutation was admitted against its resolved targets.
    FileMutation,
    /// A vision call was admitted for the files it named.
    VisionPaths,
    /// Something this session already allowed, or a rule, covered it.
    SessionGrantOrRule,
    /// The session runs unattended, or a rule covered it.
    AutoOrRule,
    /// A person was there to ask, or a rule covered it.
    InteractiveOrRule,
    /// Permissions are disabled outright.
    Yolo,
}

impl PermissionOutcomeSource {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ToolFailure => "tool_failure",
            Self::Denied => "denied",
            Self::DirectOnly => "direct_only",
            Self::Shell(source) => source.label(),
            Self::FileMutation => "file_mutation",
            Self::VisionPaths => "vision_paths",
            Self::SessionGrantOrRule => "session_grant_or_rule",
            Self::AutoOrRule => "auto_or_rule",
            Self::InteractiveOrRule => "interactive_or_rule",
            Self::Yolo => "yolo",
        }
    }
}

/// What admitted or refused one call.
#[must_use]
pub fn permission_outcome_source(
    outcome: &PermissionOutcome<'_>,
    mode: PermissionMode,
    local_grant_count: usize,
) -> PermissionOutcomeSource {
    match outcome {
        PermissionOutcome::Refused { tool_failure, .. } => {
            if tool_failure.is_some() {
                PermissionOutcomeSource::ToolFailure
            } else {
                PermissionOutcomeSource::Denied
            }
        }
        PermissionOutcome::Admitted { authority, .. } => match authority {
            ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::DirectOnly(_)) => {
                PermissionOutcomeSource::DirectOnly
            }
            ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::ShellAllowed { source, .. }) => {
                PermissionOutcomeSource::Shell(*source)
            }
            ToolExecutionAuthority::FileMutation(_) => PermissionOutcomeSource::FileMutation,
            ToolExecutionAuthority::VisionPaths(_) => PermissionOutcomeSource::VisionPaths,
            ToolExecutionAuthority::Ordinary | ToolExecutionAuthority::ScopedRead(_) => {
                if local_grant_count > 0 {
                    PermissionOutcomeSource::SessionGrantOrRule
                } else {
                    match mode {
                        PermissionMode::Auto => PermissionOutcomeSource::AutoOrRule,
                        PermissionMode::Ask => PermissionOutcomeSource::InteractiveOrRule,
                        PermissionMode::Yolo => PermissionOutcomeSource::Yolo,
                    }
                }
            }
        },
    }
}

/// Its three denying words are three of the four denial reasons, and the fourth, a refusal by
/// the automatic reviewer, is the same `deny` a person's refusal is.
#[must_use]
pub fn permission_decision_name(outcome: &PermissionOutcome<'_>) -> &'static str {
    match outcome {
        PermissionOutcome::Admitted { human_approval, .. } => match human_approval {
            HumanApprovalProvenance::Always => "always",
            HumanApprovalProvenance::None | HumanApprovalProvenance::Once => "once",
        },
        PermissionOutcome::Refused { denial, .. } => match denial {
            DenialReason::UserDenied | DenialReason::AutoDenied => "deny",
            DenialReason::PolicyDenied => "policy_denied",
            DenialReason::PermissionRequired => "permission_required",
        },
    }
}

/// Why a permission decision never came back.
#[derive(Debug, thiserror::Error)]
pub enum PermissionRequestFailedError {
    /// The call could not be reduced to a target to judge.
    #[error(transparent)]
    Target(#[from] TargetError),
    /// Nothing here can decide a file mutation that was already prepared.
    ///
    /// The absence is the news, so it is a variant.
    #[error("nothing here can decide a prepared file mutation")]
    PreparedFileMutationUnavailable,
    /// The layer that decides could not.
    #[error("{0}")]
    Unavailable(String),
}

/// Former name of [`PermissionRequestFailedError`].
pub type PermissionRequestFailed = PermissionRequestFailedError;

/// What one permission request is written down as.
///
/// Here they are one value the request carries.
pub struct PermissionTrace<'request> {
    /// Where the account goes.
    pub tracer: &'request Tracer,
    /// Which turn and step the request belongs to.
    pub trace_context: TraceContext,
    /// The call being decided.
    pub call: &'request ToolCall,
    /// The mode the decision is being made under.
    pub mode: PermissionMode,
    /// How many grants this session has already given.
    pub local_grant_count: usize,
    /// Where the call's target lies.
    pub target_class: TargetClass,
}

impl PermissionTrace<'_> {
    /// Notes that the question has been asked and is now being waited on.
    pub fn requested(&self) {
        let call_id = self.call.id.as_str();
        let name = self.call.name.as_str();
        let mode = self.mode.label();
        let grants = self.local_grant_count;
        let outside = self.target_class.label();
        trace_event!(
            self.tracer,
            PERMISSION_TRACE_SCOPE,
            "before_permission_wait",
            self.trace_context,
            "call_id={call_id} tool_name={name} permission_mode={mode} local_grants={grants} outside_workspace={outside} sandbox_outcome=not_applicable"
        );
        trace_event!(
            self.tracer,
            PERMISSION_TRACE_SCOPE,
            "permission_requested",
            self.trace_context,
            "call_id={call_id} tool_name={name} permission_mode={mode} outside_workspace={outside}"
        );
    }

    /// Notes what came back.
    pub fn settled(&self, outcome: &PermissionOutcome<'_>) {
        let call_id = self.call.id.as_str();
        let name = self.call.name.as_str();
        let mode = self.mode.label();
        let outside = self.target_class.label();
        let source = permission_outcome_source(outcome, self.mode, self.local_grant_count).label();
        let failure = match outcome {
            PermissionOutcome::Refused { tool_failure, .. } => tool_failure.as_ref(),
            PermissionOutcome::Admitted { .. } => None,
        };
        if let Some(failure) = failure {
            let bytes = failure.len();
            trace_event!(
                self.tracer,
                PERMISSION_TRACE_SCOPE,
                "after_permission_decision",
                self.trace_context,
                "call_id={call_id} tool_name={name} permission_mode={mode} decision=tool_failure approval_source={source} outside_workspace={outside} model_output_bytes={bytes}"
            );
            trace_event!(
                self.tracer,
                PERMISSION_TRACE_SCOPE,
                "permission_decision",
                self.trace_context,
                "call_id={call_id} tool_name={name} permission_mode={mode} decision=tool_failure approval_source={source} outside_workspace={outside}"
            );
            return;
        }
        let decision = permission_decision_name(outcome);
        trace_event!(
            self.tracer,
            PERMISSION_TRACE_SCOPE,
            "after_permission_decision",
            self.trace_context,
            "call_id={call_id} tool_name={name} permission_mode={mode} decision={decision} approval_source={source} outside_workspace={outside}"
        );
        trace_event!(
            self.tracer,
            PERMISSION_TRACE_SCOPE,
            "permission_decision",
            self.trace_context,
            "call_id={call_id} tool_name={name} permission_mode={mode} decision={decision} approval_source={source} outside_workspace={outside}"
        );
    }
}

/// What a failed permission request leaves the turn with.
///
/// A call whose target could not be resolved is one the tool gets to explain,
/// so that failure becomes a refusal the model can read. Anything else is a
/// failure of the layer that decides, and the turn does not get to pretend it
/// asked.
///
/// # Errors
///
/// Returns the failure it was given when the model has nothing to be told.
pub fn permission_error_outcome<'mutation>(
    trace: &PermissionTrace<'_>,
    failure: PermissionRequestFailedError,
) -> Result<PermissionOutcome<'mutation>, PermissionRequestFailedError> {
    permission_error_message(trace, failure).map(PermissionOutcome::tool_failure)
}

/// What the model is told about a failed permission request, when it is its to fix.
///
/// # Errors
///
/// Returns the failure it was given when the model has nothing to be told.
pub fn permission_error_message(
    trace: &PermissionTrace<'_>,
    failure: PermissionRequestFailedError,
) -> Result<String, PermissionRequestFailedError> {
    let call_id = trace.call.id.as_str();
    let name = trace.call.name.as_str();
    let mode = trace.mode.label();
    let outside = trace.target_class.label();
    if let PermissionRequestFailedError::Target(error) = &failure
        && let Some(message) = resolution_failure_message(trace.call, error)
    {
        trace_event!(
            trace.tracer,
            PERMISSION_TRACE_SCOPE,
            "permission_target_resolution_error",
            trace.trace_context,
            "call_id={call_id} tool_name={name} permission_mode={mode} err={error} outside_workspace={outside} approval_source=tool_layer"
        );
        return Ok(message);
    }
    trace_event!(
        trace.tracer,
        PERMISSION_TRACE_SCOPE,
        "permission_error",
        trace.trace_context,
        "call_id={call_id} tool_name={name} permission_mode={mode} err={failure} outside_workspace={outside}"
    );
    Err(failure)
}

/// Asks for a decision about one call, writing down the asking and the answer.
///
/// Here that is [`PermissionRequestFailedError::PreparedFileMutationUnavailable`], which the
/// caller's request answers with, so one pipeline serves both.
///
/// # Errors
///
/// Returns [`PermissionRequestFailedError`] when the decision never came back and
/// the model has nothing to be told about why.
pub async fn request_tool_permission_traced<'mutation, Request>(
    trace: &PermissionTrace<'_>,
    request: Request,
) -> Result<PermissionOutcome<'mutation>, PermissionRequestFailedError>
where
    Request: Future<Output = Result<PermissionOutcome<'mutation>, PermissionRequestFailedError>>,
{
    trace.requested();
    match request.await {
        Ok(outcome) => {
            trace.settled(&outcome);
            Ok(outcome)
        }
        Err(failure) => permission_error_outcome(trace, failure),
    }
}

/// Keeps everything one answer about `call` covers.
///
/// The offer is the same one a person is shown, minus the sandbox widening,
/// so answering "always" gives the turn exactly what the prompt said it would.
/// How far the offer reaches is decided by the caller, because deciding it
/// takes a filesystem.
pub async fn apply_initial_session_grants(
    grants: &mut SessionGrants,
    propagation: &dyn GrantPropagation,
    identity: &CallPermissionIdentity,
    target: &str,
    breadth: &GrantBreadth,
) {
    for grant in suggested_grants(identity, target, breadth) {
        if grant.permission.as_str() == SANDBOX_PERMISSION {
            continue;
        }
        if grant.permission.as_str() == BASH_PERMISSION
            && let Some(owner) = trogonai_harness_tooling::shell_snapshot::installed()
        {
            owner.record_shell_grant(grant.pattern.as_str());
        }
        grants.allow_uncovered(grant.clone());
        propagate_grant(propagation, &grant).await;
    }
}

/// Keeps the grants a file mutation was frozen with, telling the session about
/// the ones it did not already have.
///
/// A frozen mutation carries the grants it was decided under, and replaying it
/// must not announce an approval the session was already told about.
pub async fn apply_frozen_file_mutation_session_grants(
    grants: &mut SessionGrants,
    propagation: &dyn GrantPropagation,
    frozen: &[SessionGrant],
) {
    for grant in frozen {
        if grants.allow_uncovered(grant.clone()) {
            propagate_grant(propagation, grant).await;
        }
    }
}

/// Keeps the grants a file mutation was frozen with, telling nobody.
///
/// The same grants, for a caller assembling a set to decide with rather than
/// answering on the session's behalf.
pub fn append_frozen_file_mutation_grants(grants: &mut SessionGrants, frozen: &[SessionGrant]) {
    for grant in frozen {
        grants.allow_uncovered(grant.clone());
    }
}

/// Hands one grant to everyone who has to know about it.
async fn propagate_grant(propagation: &dyn GrantPropagation, grant: &SessionGrant) {
    propagation.retain(grant).await;
    propagation.announce(grant).await;
}

/// What the host says about whether a call names something it will run.
///
/// A call the provider already ran is not one this host is being asked to
/// register, so it is never validated. When no validator is wired, every call
/// is treated as valid rather than refused.
///
/// # Errors
///
/// Returns [`ToolInquiryFailedError`] when the host could not say.
pub async fn tool_call_validation(
    validator: Option<&dyn ToolCallValidator>,
    call: &ToolCall,
) -> Result<ToolCallValidation, ToolInquiryFailedError> {
    if call.provider_result().is_some() {
        return Ok(ToolCallValidation::Valid);
    }
    match validator {
        None => Ok(ToolCallValidation::Valid),
        Some(validator) => validator.validate(call).await,
    }
}

/// What the host says about a call before anything else looks at it.
///
/// # Errors
///
/// Returns [`ToolInquiryFailedError`] when the host could not say.
pub async fn registered_tool_validation_failure(
    validator: Option<&dyn ToolCallValidator>,
    call: &ToolCall,
) -> Result<Option<ToolExecutionResult>, ToolInquiryFailedError> {
    Ok(match tool_call_validation(validator, call).await? {
        ToolCallValidation::NotRegistered | ToolCallValidation::Valid => None,
        ToolCallValidation::Failure(reason) => Some(ToolExecutionResult::failure(reason)),
    })
}

/// Why the tool a call names cannot be reached, when it cannot.
///
/// # Errors
///
/// Returns [`ToolInquiryFailedError`] when the host could not say.
pub async fn tool_availability_failure(
    availability: Option<&dyn ToolAvailability>,
    call: &ToolCall,
) -> Result<Option<ToolExecutionResult>, ToolInquiryFailedError> {
    if call.provider_result().is_some() {
        return Ok(None);
    }
    let Some(availability) = availability else {
        return Ok(None);
    };
    Ok(availability.unavailable(call).await?.map(ToolExecutionResult::failure))
}

/// Why a step will not run the calls its answer arrived with.
///
/// That is the whole of the decision, so it is the decision that is named here rather than the
/// four arms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedCalls {
    /// Two calls in one answer claimed the same identity.
    DuplicateIdentity,
    /// A call claimed the identity of one an earlier step of this turn already ran.
    ///
    /// The id is what the turn knows a call by: its recorded steps, a resumed
    /// turn's account of what already ran, the provider's own replay state and an
    /// MCP server's idempotency key all name the call by it. A second call under
    /// that name is not a new call to any of them, so it is refused before it runs
    /// or is written down rather than left to fail as a record that cannot be kept.
    ReusedIdentity,
    /// What the provider ran and what it reported do not add up.
    ProviderResult(ProviderResultFault),
    /// A provider-executed call carried arguments that are not one document.
    ProviderArguments,
    /// A call named itself at a length no conversation record could hold.
    UnstorableIdentity(IdentityField),
}

impl RefusedCalls {
    /// What stops this answer's calls from running, when something does.
    ///
    /// An answer that did not complete, or that asked for nothing, has no calls
    /// to refuse: whatever is wrong with it is wrong somewhere else. The answer
    /// is read against `turn_messages`, the turn it would join, because a call id
    /// an earlier step already answered is taken for the rest of the turn.
    #[must_use]
    pub fn of(answer: &ProviderCompletion, turn_messages: &[Message]) -> Option<Self> {
        if answer.disposition() != Disposition::Completed || answer.tool_calls.is_empty() {
            return None;
        }
        match answer.tool_admission() {
            ToolAdmission::Admitted => {
                if answer
                    .tool_calls
                    .iter()
                    .any(|call| has_tool_result(turn_messages, &call.id))
                {
                    return Some(Self::ReusedIdentity);
                }
                None
            }
            ToolAdmission::RejectedDuplicateIdentity => Some(Self::DuplicateIdentity),
            ToolAdmission::RejectedProviderResult(fault) => Some(Self::ProviderResult(fault)),
            ToolAdmission::RejectedProviderArguments => Some(Self::ProviderArguments),
            ToolAdmission::RejectedUnstorableIdentity(field) => Some(Self::UnstorableIdentity(field)),
        }
    }

    /// How the turn's one finish line names this ending.
    #[must_use]
    pub const fn outcome(&self) -> PromptOutcome {
        match self {
            Self::DuplicateIdentity | Self::ReusedIdentity => PromptOutcome::DuplicateToolIdentity,
            Self::ProviderResult(_) => PromptOutcome::MalformedProviderResult,
            Self::ProviderArguments => PromptOutcome::MalformedProviderToolArguments,
            Self::UnstorableIdentity(_) => PromptOutcome::UnstorableToolIdentity,
        }
    }

    /// Which side of the answer the refusal is about.
    ///
    /// The trace says this, and it is the difference between a call the runtime was
    /// going to run and one the provider already ran.
    #[must_use]
    pub const fn provenance(&self) -> Option<&'static str> {
        match self {
            Self::DuplicateIdentity | Self::ReusedIdentity | Self::UnstorableIdentity(_) => None,
            Self::ProviderResult(_) | Self::ProviderArguments => Some("provider_executed"),
        }
    }

    /// What the trace calls the fault.
    #[must_use]
    pub const fn fault(&self) -> &'static str {
        match self {
            Self::DuplicateIdentity => "duplicate",
            Self::ReusedIdentity => "reused",
            Self::ProviderResult(fault) => fault.label(),
            Self::ProviderArguments => "malformed_json",
            Self::UnstorableIdentity(_) => "too_long",
        }
    }

    /// Which identifier of the call the refusal is about, when it is about one.
    ///
    /// Only an unstorable identity names a field: the other refusals are about
    /// the answer as a whole.
    #[must_use]
    pub const fn field(&self) -> Option<&'static str> {
        match self {
            Self::UnstorableIdentity(field) => Some(field.label()),
            Self::DuplicateIdentity | Self::ReusedIdentity | Self::ProviderResult(_) | Self::ProviderArguments => None,
        }
    }

    /// Whether the rows are closed as arguments nobody could read.
    ///
    /// Every other refusal closes them as calls that were never admitted, which
    /// is a different sentence in front of the person and a different row.
    #[must_use]
    pub const fn closes_rows_as_malformed_arguments(&self) -> bool {
        matches!(self, Self::ProviderArguments)
    }
}

#[cfg(test)]
mod tests;
