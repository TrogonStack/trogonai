//! What a failed tool call says to the model.
//!
//! Every string that came from outside the runtime is masked on the way in, because a
//! failure body is where a command's own output ends up, and a command that
//! echoed its `Authorization` header would otherwise put it in the transcript
//! and in the next request.

use std::path::Path;

use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use trogonai_harness_host::HostFailureError;
use trogonai_harness_text::mask_secrets;
use trogonai_harness_types::{ArgumentDiagnostic, ArgumentFailure, ToolName};

use crate::{DenialReason, DenyingRule};

mod constants;
use constants::ADAPTER_FAILURE_PREFIXES;
pub use constants::{
    EXECUTION_FAILED_TYPE, INVALID_ACTION_FIELDS_CODE, MCP_AUTHORITY_CHANGED, MCP_INPUT_TIMED_OUT,
    PERMISSION_DENIED_TYPE, REVIEW_HELD_TYPE,
};

/// Any reason carried by a permission denial or safety-review hold body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPermissionDenialReason {
    /// The user declined.
    UserDenied,
    /// A legacy automatic classifier declined.
    AutoDenied,
    /// Safety review advised caution.
    ReviewCaution,
    /// Safety review could not inspect the complete action.
    ReviewEvidenceIncomplete,
    /// Safety review was unavailable.
    ReviewUnavailable,
    /// A stored rule forbids the call.
    PolicyDenied,
    /// The call needs a grant that does not exist yet.
    PermissionRequired,
}

impl From<DenialReason> for ToolPermissionDenialReason {
    fn from(reason: DenialReason) -> Self {
        match reason {
            DenialReason::UserDenied => Self::UserDenied,
            DenialReason::AutoDenied => Self::AutoDenied,
            DenialReason::PolicyDenied => Self::PolicyDenied,
            DenialReason::PermissionRequired => Self::PermissionRequired,
        }
    }
}

/// Why automatic safety review could not return a usable decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewCause {
    /// No reviewer was configured.
    ReviewerUnconfigured,
    /// Required override context was absent.
    OverrideContextMissing,
    /// The configured override failed.
    OverrideFailed,
    /// No transport was configured.
    TransportUnconfigured,
    /// Review context was invalid.
    InvalidContext,
    /// Review-packet construction timed out.
    ConstructionTimedOut,
    /// Review-packet construction failed.
    ConstructionFailed,
    /// The transport call failed.
    TransportCallFailed,
    /// The transport reported a transient failure.
    TransportTransient,
    /// The transport reported a permanent failure.
    TransportPermanent,
    /// The transport timed out.
    TransportTimedOut,
    /// The turn exhausted its review budget.
    TurnReviewBudgetExhausted,
    /// Provider context was absent.
    ProviderContextMissing,
    /// The provider failed.
    ProviderFailed,
    /// Completion text was invalid.
    CompletionText,
    /// Completion tool-call count was invalid.
    CompletionToolCallCount,
    /// Completion tool name was invalid.
    CompletionToolName,
    /// Completion arguments did not preserve the reviewed action.
    CompletionArgumentIntegrity,
    /// Completion arguments were not valid JSON.
    ArgumentsJson,
    /// Completion arguments had the wrong shape.
    ArgumentsShape,
    /// Completion arguments carried an invalid decision.
    ArgumentsDecision,
}

/// One fact attached to a failure, in the type the model should read it as.
///
/// A count that arrives as a string is a count the reader has to parse back, so
/// a number stays a number and a flag stays a flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetailValue {
    /// Text, masked before it is written.
    Text(String),
    /// A signed number, such as an exit code.
    Integer(i64),
    /// An unsigned number, such as a byte count.
    Unsigned(u64),
    /// A flag.
    Boolean(bool),
}

/// A named fact about a failure.
///
/// The name is the runtime's own JSON key rather than anything a tool was handed, so it
/// is written as it stands; the value may be anything a command printed and is
/// masked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    name: String,
    value: DetailValue,
}

impl Detail {
    /// Text, which is masked when the body is written.
    #[must_use]
    pub fn text(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: DetailValue::Text(value.into()),
        }
    }

    /// A signed number.
    #[must_use]
    pub fn integer(name: impl Into<String>, value: i64) -> Self {
        Self {
            name: name.into(),
            value: DetailValue::Integer(value),
        }
    }

    /// An unsigned number.
    #[must_use]
    pub fn unsigned(name: impl Into<String>, value: u64) -> Self {
        Self {
            name: name.into(),
            value: DetailValue::Unsigned(value),
        }
    }

    /// A flag.
    #[must_use]
    pub fn boolean(name: impl Into<String>, value: bool) -> Self {
        Self {
            name: name.into(),
            value: DetailValue::Boolean(value),
        }
    }

    /// The JSON key this fact is written under.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What it says.
    #[must_use]
    pub const fn value(&self) -> &DetailValue {
        &self.value
    }
}

/// A call that ran and failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionFailure {
    tool_name: ToolName,
    message: String,
    details: Vec<Detail>,
    suggestion: Option<String>,
}

impl ExecutionFailure {
    /// A failure of `tool_name` described by `message`.
    #[must_use]
    pub fn new(tool_name: ToolName, message: impl Into<String>) -> Self {
        Self {
            tool_name,
            message: message.into(),
            details: Vec::new(),
            suggestion: None,
        }
    }

    /// The same failure carrying one more fact.
    #[must_use]
    pub fn with_detail(mut self, detail: Detail) -> Self {
        self.details.push(detail);
        self
    }

    /// The same failure carrying what the model should do next.
    #[must_use]
    pub fn suggesting(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestion = Some(suggestion.into());
        self
    }

    /// The body for a tool that failed with the runtime error named `error`.
    #[must_use]
    pub fn from_error_name(tool_name: ToolName, error: &str) -> Self {
        let mut failure = Self::new(
            tool_name,
            execution_error_message(error).unwrap_or("Tool execution failed"),
        )
        .with_detail(Detail::text("error", error));
        if let Some(suggestion) = execution_error_suggestion(error) {
            failure = failure.suggesting(suggestion);
        }
        failure
    }

    /// The body for a path the operating system itself refused.
    ///
    /// Kept apart from every other failure because no runtime permission can grant
    /// it: the suggestion has to send the model to the user rather than to a
    /// narrower rule, and a retry of the same path cannot succeed.
    #[must_use]
    pub fn access_denied(tool_name: ToolName, path: &Path, error: &str) -> Self {
        Self::new(tool_name, "Operating system denied filesystem access")
            .with_detail(Detail::text("path", path.to_string_lossy()))
            .with_detail(Detail::text("error", error))
            .suggesting(access_denied_suggestion())
    }

    /// The body for arguments that were not a JSON document.
    #[must_use]
    pub fn malformed_arguments(tool_name: ToolName) -> Self {
        Self::new(tool_name, "Tool arguments were not valid JSON.")
            .suggesting("Reissue the tool call with complete valid JSON arguments matching the tool schema.")
    }

    /// The body for arguments the runtime diagnosed as malformed before replacing them.
    ///
    /// The conversation replays such a call with `{}`, so the body says so and
    /// reports how much input arrived and where parsing stopped. It never
    /// quotes the rejected bytes.
    #[must_use]
    pub fn diagnosed_malformed_arguments(tool_name: ToolName, diagnostic: ArgumentDiagnostic) -> Self {
        let failure = diagnostic.failure();
        let (message, suggestion) = match failure {
            ArgumentFailure::Truncated => (
                "Tool arguments ended before the JSON was complete, so trogonai did not run the call. The conversation shows its arguments as {}.",
                "Reissue the complete call. Your arguments stopped after received_bytes; keep long arguments concise or split the work into smaller calls.",
            ),
            ArgumentFailure::SyntaxError { .. } => (
                "Tool arguments were not valid JSON, so trogonai did not run the call. The conversation shows its arguments as {}.",
                "Reissue the call with valid JSON. Parsing failed at error_offset; escape quotes, backslashes, and newlines inside strings.",
            ),
            ArgumentFailure::RejectedValue => (
                "Tool arguments repeated an object key or held a value trogonai cannot accept, so trogonai did not run the call. The conversation shows its arguments as {}.",
                "Reissue the call with each object key used once and values matching the tool schema.",
            ),
        };
        let mut body = Self::new(tool_name, message)
            .with_detail(Detail::text("failure", failure.as_str()))
            .with_detail(Detail::unsigned(
                "received_bytes",
                u64::try_from(diagnostic.received_bytes()).unwrap_or(u64::MAX),
            ));
        if let Some(offset) = diagnostic.error_offset() {
            body = body.with_detail(Detail::unsigned(
                "error_offset",
                u64::try_from(offset).unwrap_or(u64::MAX),
            ));
        }
        body.suggesting(suggestion)
    }

    /// The body for valid JSON arguments whose root was not an object.
    #[must_use]
    pub fn non_object_arguments(tool_name: ToolName) -> Self {
        Self::new(
            tool_name,
            "Tool arguments must be a JSON object. The call was not executed.",
        )
        .suggesting("Reissue the tool call with a JSON object matching the tool schema.")
    }

    /// The body for a call a lifecycle hook stopped, in the hook's own words.
    #[must_use]
    pub fn blocked_before_use(tool_name: ToolName, reason: impl Into<String>) -> Self {
        Self::new(tool_name, reason)
            .suggesting("Do not retry the same tool call unchanged. Adjust the request or use an allowed alternative.")
    }

    /// The body for a lifecycle check that could not decide and so refused.
    #[must_use]
    pub fn failed_closed(tool_name: ToolName) -> Self {
        Self::new(
            tool_name,
            "Tool use was blocked because a pre-execution lifecycle check failed.",
        )
        .suggesting("Do not retry unchanged. Adjust the request or try a safer alternative.")
    }

    /// The call that failed.
    #[must_use]
    pub const fn tool_name(&self) -> &ToolName {
        &self.tool_name
    }

    /// What went wrong, as the model reads it.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The facts attached to it, in the order they were added.
    #[must_use]
    pub fn details(&self) -> &[Detail] {
        &self.details
    }

    /// What the model should do next, when there is something to say.
    #[must_use]
    pub fn suggestion(&self) -> Option<&str> {
        self.suggestion.as_deref()
    }

    /// The tool-result body, masked.
    #[must_use]
    pub fn to_json(&self) -> String {
        let message = mask_secrets(&self.message).into_string();
        let suggestion = self.suggestion.as_deref().map(|text| mask_secrets(text).into_string());
        write_body(&ExecutionWire {
            kind: EXECUTION_FAILED_TYPE,
            tool_name: mask_secrets(self.tool_name.as_str()).into_string(),
            message,
            details: (!self.details.is_empty()).then_some(Details(&self.details)),
            suggestion,
        })
    }
}

/// A call that was refused before it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionDenied {
    tool_name: ToolName,
    reason: DenialReason,
    rule: Option<DenyingRule>,
    refusals_this_turn: u32,
}

impl PermissionDenied {
    /// The refusal of `tool_name` for `reason`.
    #[must_use]
    pub const fn new(tool_name: ToolName, reason: DenialReason) -> Self {
        Self {
            tool_name,
            reason,
            rule: None,
            refusals_this_turn: 0,
        }
    }

    /// The same refusal, naming the stored rule that made it when one did.
    #[must_use]
    pub fn with_rule(mut self, rule: Option<DenyingRule>) -> Self {
        self.rule = rule;
        self
    }

    /// The same refusal, saying how many calls its rule has refused this turn, this one included.
    ///
    /// A model refused by a rule tends to try a slightly different call the same
    /// rule refuses too. Each attempt looks new to a counter keyed on the exact
    /// arguments, so the count is kept per rule by the turn and only shown here.
    #[must_use]
    pub const fn with_refusals_this_turn(mut self, count: u32) -> Self {
        self.refusals_this_turn = count;
        self
    }

    fn repeated(&self) -> bool {
        self.rule.is_some() && self.refusals_this_turn >= 2
    }

    /// The call that was refused.
    #[must_use]
    pub const fn tool_name(&self) -> &ToolName {
        &self.tool_name
    }

    /// Which kind of refusal this was.
    #[must_use]
    pub const fn reason(&self) -> DenialReason {
        self.reason
    }

    /// Why, in the words the model is shown.
    ///
    /// A shell refusal and a network refusal are named for what was refused
    /// rather than described in one sentence covering both, because the model
    /// chooses its next action from this.
    #[must_use]
    pub fn message(&self) -> &'static str {
        match self.reason {
            DenialReason::UserDenied => "Permission denied by user",
            DenialReason::AutoDenied => "Blocked by automatic safety policy",
            DenialReason::PolicyDenied => {
                if is_network_tool(&self.tool_name) {
                    "Network or browser access was denied by configured policy"
                } else {
                    "Tool access was denied by configured policy"
                }
            }
            DenialReason::PermissionRequired => {
                if needs_shell_approval(&self.tool_name) {
                    "Shell command approval is required before this tool can run"
                } else if is_network_tool(&self.tool_name) {
                    "Network or browser approval is required before this tool can run"
                } else {
                    "Tool approval is required before this tool can run"
                }
            }
        }
    }

    /// What to do instead, which differs by who refused.
    ///
    /// A user who said no is not a prompt that was never shown: the first must
    /// not be asked again, and the second can be if the session is rerun where
    /// asking is possible.
    ///
    /// A rule whose author said what to do instead is the better answer than any
    /// general advice, so the suggestion points at it.
    #[must_use]
    pub fn suggestion(&self) -> &'static str {
        if self.repeated() {
            return "The tool did not run. This rule has refused more than one call this turn. Stop trying variations of this call: follow the rule's fix if it has one, otherwise tell the user what is blocked.";
        }
        if self.rule.as_ref().is_some_and(|rule| rule.fix().is_some()) {
            return "The tool did not run. Do not retry unchanged; do what the rule's fix says instead.";
        }
        match self.reason {
            DenialReason::UserDenied => {
                "The tool did not run. Do not retry unchanged; explain the denial or use a safer allowed alternative."
            }
            DenialReason::AutoDenied => {
                "The tool did not run. This is a legacy automatic denial; choose a materially different safe action or explain the blocker."
            }
            DenialReason::PolicyDenied => {
                "The tool did not run. Do not retry unchanged; explain the configured policy blocker or use an allowed alternative."
            }
            DenialReason::PermissionRequired => {
                "The tool did not run. Noninteractive mode cannot show an approval prompt. Rerun interactively to approve, or configure a narrow permission rule before retrying."
            }
        }
    }

    /// The tool-result body, masked.
    #[must_use]
    pub fn to_json(&self) -> String {
        write_body(&DeniedWire {
            kind: PERMISSION_DENIED_TYPE,
            tool_name: mask_secrets(self.tool_name.as_str()).into_string(),
            message: mask_secrets(self.message()).into_string(),
            reason: self.reason,
            denied: true,
            rule: self.rule.as_ref().map(|rule| mask_secrets(rule.rule()).into_string()),
            fix: self
                .rule
                .as_ref()
                .and_then(DenyingRule::fix)
                .map(|fix| mask_secrets(fix).into_string()),
            refused_this_turn: self.repeated().then_some(self.refusals_this_turn),
            suggestion: mask_secrets(self.suggestion()).into_string(),
        })
    }
}

/// A call that safety review held before it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewHeld {
    tool_name: ToolName,
    reason: ReviewHeldReason,
    advice: Option<String>,
    review_cause: Option<ReviewCause>,
}

/// The safety-review reasons valid in a review-hold body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewHeldReason {
    /// Review advised caution.
    Caution,
    /// Review could not inspect the complete exact action.
    EvidenceIncomplete,
    /// Review was unavailable.
    Unavailable,
}

impl ReviewHeldReason {
    const fn denial_reason(self) -> ToolPermissionDenialReason {
        match self {
            Self::Caution => ToolPermissionDenialReason::ReviewCaution,
            Self::EvidenceIncomplete => ToolPermissionDenialReason::ReviewEvidenceIncomplete,
            Self::Unavailable => ToolPermissionDenialReason::ReviewUnavailable,
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::Caution => "Action held after safety review",
            Self::EvidenceIncomplete => "Safety review evidence incomplete; action held",
            Self::Unavailable => "Safety reviewer unavailable; action held",
        }
    }

    const fn suggestion(self) -> &'static str {
        match self {
            Self::Caution => {
                "The action did not run. Use the review advice to choose a materially different safe action, or explain why no safe path remains."
            }
            Self::EvidenceIncomplete => {
                "The action did not run because safety review could not inspect the complete exact action. Do not retry unchanged; reduce the action or supporting evidence to fit the review limits, or choose a materially different fully inspectable action."
            }
            Self::Unavailable => {
                "The action did not run because safety review was unavailable. Continue with a different safe action or retry later."
            }
        }
    }
}

impl ReviewHeld {
    /// A safety-review hold of `tool_name` for `reason`.
    #[must_use]
    pub const fn new(tool_name: ToolName, reason: ReviewHeldReason) -> Self {
        Self {
            tool_name,
            reason,
            advice: None,
            review_cause: None,
        }
    }

    /// The same hold carrying review advice.
    #[must_use]
    pub fn with_advice(mut self, advice: impl Into<String>) -> Self {
        self.advice = Some(advice.into());
        self
    }

    /// The same hold carrying why review was unavailable.
    #[must_use]
    pub const fn with_review_cause(mut self, review_cause: ReviewCause) -> Self {
        self.review_cause = Some(review_cause);
        self
    }

    /// The tool-result body, masked.
    #[must_use]
    pub fn to_json(&self) -> String {
        let advice = self
            .advice
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|value| mask_secrets(value).into_string());
        write_body(&ReviewHeldWire {
            kind: REVIEW_HELD_TYPE,
            tool_name: self.tool_name.as_str(),
            message: self.reason.message(),
            reason: self.reason.denial_reason(),
            review_cause: self.review_cause,
            held: true,
            advice,
            suggestion: self.reason.suggestion(),
        })
    }
}

/// Whether `output` is a body written for a call that was refused.
#[must_use]
pub fn is_permission_denied(output: &str) -> bool {
    error_type_is(output, PERMISSION_DENIED_TYPE)
}

/// Whether `output` is a body written for a call held by safety review.
#[must_use]
pub fn is_review_held(output: &str) -> bool {
    error_type_is(output, REVIEW_HELD_TYPE)
}

/// Which refusal `output` recorded, when it recorded one at all.
#[must_use]
pub fn denial_reason(output: &str) -> Option<DenialReason> {
    match permission_denial_reason(output)? {
        ToolPermissionDenialReason::UserDenied => Some(DenialReason::UserDenied),
        ToolPermissionDenialReason::AutoDenied => Some(DenialReason::AutoDenied),
        ToolPermissionDenialReason::PolicyDenied => Some(DenialReason::PolicyDenied),
        ToolPermissionDenialReason::PermissionRequired => Some(DenialReason::PermissionRequired),
        ToolPermissionDenialReason::ReviewCaution
        | ToolPermissionDenialReason::ReviewEvidenceIncomplete
        | ToolPermissionDenialReason::ReviewUnavailable => None,
    }
}

/// Which permission or review reason `output` recorded, when type and reason agree.
#[must_use]
pub fn permission_denial_reason(output: &str) -> Option<ToolPermissionDenialReason> {
    let root: serde_json::Value = serde_json::from_str(output).ok()?;
    let error = root.get("error")?;
    let kind = error.get("type")?.as_str()?;
    let review_held = kind == REVIEW_HELD_TYPE;
    if !review_held && kind != PERMISSION_DENIED_TYPE {
        return None;
    }
    let reason = error.get("reason")?.as_str()?;
    let reason: ToolPermissionDenialReason =
        serde_json::from_value(serde_json::Value::String(reason.to_owned())).ok()?;
    let review_reason = matches!(
        reason,
        ToolPermissionDenialReason::ReviewCaution
            | ToolPermissionDenialReason::ReviewEvidenceIncomplete
            | ToolPermissionDenialReason::ReviewUnavailable
    );
    (review_held == review_reason).then_some(reason)
}

/// Whether `output` is a body written for a call that ran and failed.
#[must_use]
pub fn is_execution_failure(output: &str) -> bool {
    error_type_is(output, EXECUTION_FAILED_TYPE)
}

/// Whether `output` is a tool result the runtime should count as a failure.
#[must_use]
pub fn is_failure(output: &str) -> bool {
    ToolOutputClassification::of(output).is_failure()
}

/// The message for a runtime error the runtime has something better to say about.
///
/// `None` means the error name is all there is to report, which is what a tool
/// result reads as "Tool execution failed" plus the name.
#[must_use]
pub fn execution_error_message(error: &str) -> Option<&'static str> {
    match error {
        MCP_INPUT_TIMED_OUT => Some("MCP elicitation timed out while user input was pending"),
        MCP_AUTHORITY_CHANGED => Some("MCP configuration or authority changed before execution"),
        _ => None,
    }
}

/// What to do about a runtime error the runtime has something better to say about.
#[must_use]
pub fn execution_error_suggestion(error: &str) -> Option<&'static str> {
    match error {
        MCP_INPUT_TIMED_OUT => Some(
            "Tell the user the form timed out with input pending, then retry only if they want to complete it again.",
        ),
        MCP_AUTHORITY_CHANGED => {
            Some("Retry the tool on the next model step so trogonai can validate it against the current MCP runtime.")
        }
        _ => None,
    }
}

/// Whether a host refused because the operating system did.
///
/// A host reports one refusal, so there is one arm to match.
#[must_use]
pub const fn is_access_denied(failure: &HostFailureError) -> bool {
    matches!(failure, HostFailureError::PermissionDenied)
}

/// What a tool result turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOutputClassification {
    /// A body this file wrote for a call that ran and failed.
    StructuredExecutionFailure,
    /// The sentence an older tool wrote instead of a body.
    ActiveLegacyFailure,
    /// A tool saying it could not do what was asked, which is an answer rather
    /// than a failure of the call.
    AdapterSemanticFailure,
    /// Output of a call that did what it was asked.
    NonFailure,
}

impl ToolOutputClassification {
    /// What `output` is.
    #[must_use]
    pub fn of(output: &str) -> Self {
        if error_type_is(output, EXECUTION_FAILED_TYPE) {
            return Self::StructuredExecutionFailure;
        }
        if output.starts_with("Tool ") && output.contains("failed:") {
            return Self::ActiveLegacyFailure;
        }
        if ADAPTER_FAILURE_PREFIXES.iter().any(|prefix| output.starts_with(prefix)) {
            return Self::AdapterSemanticFailure;
        }
        Self::NonFailure
    }

    /// Whether the runtime counts this as the call having failed.
    ///
    /// An adapter saying "no such file" answered the question it was asked, so
    /// it is not a failed call, and retrying it would loop.
    #[must_use]
    pub const fn is_failure(self) -> bool {
        matches!(self, Self::StructuredExecutionFailure | Self::ActiveLegacyFailure)
    }
}

/// Two fields of a tool call that cannot both be given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldConflict {
    first: String,
    second: String,
}

impl FieldConflict {
    /// The pair `first` and `second`, which the caller gave together.
    #[must_use]
    pub fn new(first: impl Into<String>, second: impl Into<String>) -> Self {
        Self {
            first: first.into(),
            second: second.into(),
        }
    }

    /// One of the two.
    #[must_use]
    pub fn first(&self) -> &str {
        &self.first
    }

    /// The other.
    #[must_use]
    pub fn second(&self) -> &str {
        &self.second
    }
}

impl Serialize for FieldConflict {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        [self.first.as_str(), self.second.as_str()].serialize(serializer)
    }
}

/// What was wrong with the fields of one action, and what is allowed instead.
///
/// This is the correction a tool with several actions hands back, so the model
/// can reissue the call rather than guess which field it should not have sent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FieldCorrection {
    /// The action the call named.
    pub action: String,
    /// Fields that action does not take.
    pub invalid_fields: Vec<String>,
    /// Fields it needs that were not given.
    pub missing_fields: Vec<String>,
    /// Every field it does take.
    pub allowed_fields: Vec<String>,
    /// Pairs that cannot be given together.
    pub conflicts: Vec<FieldConflict>,
}

impl FieldCorrection {
    /// The correction as a tool-result body.
    ///
    /// Not masked: every string in it is a field name out of the runtime's own schema.
    #[must_use]
    pub fn to_json(&self) -> String {
        write_body(&CorrectionWire {
            code: INVALID_ACTION_FIELDS_CODE,
            correction: self,
        })
    }

    /// What a body of this shape says, when `output` is one.
    ///
    /// Reads back only the count, because the caller asking is deciding whether
    /// the model was corrected rather than what it was corrected about.
    #[must_use]
    pub fn inspect(output: &str) -> Option<FieldCorrectionView> {
        let root: serde_json::Value = serde_json::from_str(output).ok()?;
        let error = root.get("error")?;
        let code = error.get("code")?.as_str()?;
        if code == "invalid_shell_request" {
            if error.get("executed")?.as_bool()? {
                return None;
            }
            let problems = error.get("problems")?.as_array()?;
            if problems.is_empty() || problems.iter().any(|problem| !problem.is_string()) {
                return None;
            }
            return Some(FieldCorrectionView {
                invalid_field_count: problems.len(),
            });
        }
        if code != INVALID_ACTION_FIELDS_CODE {
            return None;
        }
        error.get("action")?.as_str()?;
        let invalid_fields = error.get("invalid_fields")?.as_array()?;
        Some(FieldCorrectionView {
            invalid_field_count: invalid_fields.len(),
        })
    }
}

/// What was read back out of a correction body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldCorrectionView {
    invalid_field_count: usize,
}

impl FieldCorrectionView {
    /// How many fields the action does not take.
    #[must_use]
    pub const fn invalid_field_count(self) -> usize {
        self.invalid_field_count
    }
}

fn is_network_tool(tool_name: &ToolName) -> bool {
    tool_name.as_str() == "web_search"
}

fn needs_shell_approval(tool_name: &ToolName) -> bool {
    trogonai_harness_types::command_tool::is_command_tool(tool_name.as_str())
}

fn access_denied_suggestion() -> &'static str {
    if cfg!(target_os = "macos") {
        return "Do not retry this path unchanged or propose a symlink. trogonai-agent permissions cannot override the operating system. If the path is in a protected folder such as Desktop, Documents, or Downloads, ask the user to grant the terminal app Files and Folders or Full Disk Access. Otherwise, ask the user to correct OS filesystem permissions or move/copy the project to an accessible location.";
    }
    "Do not retry this path unchanged or propose a symlink. trogonai-agent permissions cannot override the operating system. Ask the user to correct OS filesystem permissions or move/copy the project to an accessible location."
}

/// Reads only the body at the start of `output`: a runtime note the model is
/// shown can follow it in the same text.
fn error_type_is(output: &str, expected: &str) -> bool {
    let Some(Ok(root)) = serde_json::Deserializer::from_str(output)
        .into_iter::<serde_json::Value>()
        .next()
    else {
        return false;
    };
    root.get("error")
        .and_then(|error| error.get("type"))
        .and_then(serde_json::Value::as_str)
        == Some(expected)
}

#[expect(
    clippy::expect_used,
    reason = "every failure body is a struct of strings, numbers and string-keyed maps, which serde_json always serializes"
)]
fn write_body<T: Serialize>(error: &T) -> String {
    serde_json::to_string(&Body { error }).expect("a failure body serializes")
}

/// Every body is one `error` object, so a reader can tell one from tool output
/// by its shape before it knows which failure it is.
#[derive(Serialize)]
struct Body<'a, T> {
    error: &'a T,
}

#[derive(Serialize)]
struct DeniedWire {
    #[serde(rename = "type")]
    kind: &'static str,
    tool_name: String,
    message: String,
    reason: DenialReason,
    denied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    rule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refused_this_turn: Option<u32>,
    suggestion: String,
}

#[derive(Serialize)]
struct ReviewHeldWire<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    tool_name: &'a str,
    message: &'static str,
    reason: ToolPermissionDenialReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_cause: Option<ReviewCause>,
    held: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    advice: Option<String>,
    suggestion: &'static str,
}

#[derive(Serialize)]
struct ExecutionWire<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    tool_name: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Details<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suggestion: Option<String>,
}

#[derive(Serialize)]
struct CorrectionWire<'a> {
    code: &'static str,
    #[serde(flatten)]
    correction: &'a FieldCorrection,
}

struct Details<'a>(&'a [Detail]);

impl Serialize for Details<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for detail in self.0 {
            match &detail.value {
                DetailValue::Text(text) => {
                    map.serialize_entry(&detail.name, mask_secrets(text).as_str())?;
                }
                DetailValue::Integer(number) => map.serialize_entry(&detail.name, number)?,
                DetailValue::Unsigned(number) => map.serialize_entry(&detail.name, number)?,
                DetailValue::Boolean(flag) => map.serialize_entry(&detail.name, flag)?,
            }
        }
        map.end()
    }
}

#[cfg(test)]
mod tests;
