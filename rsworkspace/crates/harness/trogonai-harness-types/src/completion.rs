//! What a provider said a turn was, and whether the runtime may act on it.
//!
//! Two questions are asked of every completion and they are deliberately
//! separate. Disposition asks what happened: did the turn finish, get truncated,
//! fail, or stop mid-flight. Admission asks whether the tool calls in it are
//! trustworthy enough to run. A completion can be well-formed and inadmissible,
//! and running its tools anyway is how a provider's bad payload becomes the runtime's
//! side effect.

use serde::{Deserialize, Serialize};

use crate::{Billing, FinishReason, Provenance, ProviderUsage, ToolCall};

mod constants;
pub use constants::MAX_CONVERSATION_IDENTITY_BYTES;

/// Why a tool call's identity on the wire was unusable.
///
/// A constructed [`ToolCall`] always has a valid id, so this describes what a
/// gateway payload contained, not a state a call can be in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolIdentityFault {
    /// No id field.
    Absent,
    /// An id field holding an empty string.
    Empty,
    /// An id field that was not a string.
    WrongType,
}

impl ToolIdentityFault {
    /// The wire spelling, which is what a message about the fault names.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Empty => "empty",
            Self::WrongType => "wrong_type",
        }
    }
}

/// Why a provider-executed result could not be trusted.
///
/// Reported by whoever decodes the gateway payload. Admission refuses the whole
/// completion when one is present rather than dropping the offending call,
/// because a payload the runtime cannot fully account for is one where the missing part
/// may be the part that mattered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderResultFault {
    /// The call's identity was unusable.
    Identity(ToolIdentityFault),
    /// A result arrived for an id no call claimed.
    Unmatched,
    /// More than one call could own the result.
    Ambiguous,
    /// A provider-executed call arrived without its result.
    MissingResult,
    /// The stream ended mid-argument.
    IncompleteStreamedInput,
    /// Arguments were present but not usable.
    InvalidToolInput,
    /// Two payload fields disagreed on the tool's name.
    ConflictingToolName,
    /// A provider-executed entry was structurally malformed.
    MalformedProviderExecuted,
    /// The payload claimed both provenances for one call.
    ProvenanceContradiction,
    /// A preliminary entry was malformed.
    MalformedPreliminary,
    /// Two results claimed the same call.
    DuplicateResult,
}

impl ProviderResultFault {
    /// The wire spelling, which is what a message about the fault names.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Identity(fault) => fault.label(),
            Self::Unmatched => "unmatched",
            Self::Ambiguous => "ambiguous",
            Self::MissingResult => "missing_result",
            Self::IncompleteStreamedInput => "incomplete_streamed_input",
            Self::InvalidToolInput => "invalid_tool_input",
            Self::ConflictingToolName => "conflicting_tool_name",
            Self::MalformedProviderExecuted => "malformed_provider_executed",
            Self::ProvenanceContradiction => "provenance_contradiction",
            Self::MalformedPreliminary => "malformed_preliminary",
            Self::DuplicateResult => "duplicate_result",
        }
    }
}

/// Why a provider turn failed, when the failure says something about whether
/// asking again could work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFailureCause {
    /// The gateway stopped producing a stream it had opened.
    GatewayStreamTimeout,
    /// The provider refused in a way that asking again will not change.
    NonRetryable,
    /// The provider asked the runtime to slow down.
    RateLimited,
    /// The answer arrived whole, and what the model wrote in it cannot be used.
    MalformedAnswer,
    /// The account is out of credit or over a spend cap, so no wait will clear
    /// it; the turn ends as it does for the same refusal over HTTP.
    QuotaExhausted,
}

/// The settled payload of one provider turn.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderCompletion {
    /// Assistant text, when the turn produced any.
    pub content: Option<String>,
    /// Tool calls the model requested, in the order it requested them.
    pub tool_calls: Vec<ToolCall>,
    /// Generation identity, when the gateway reported a well-formed one.
    pub generation_id: Option<crate::GenerationId>,
    /// The gateway provider that served the turn, when the gateway said.
    pub served_provider: Option<crate::ServedProvider>,
    /// The processing tier explicitly confirmed by the provider.
    pub served_service_tier: Option<crate::service_tier::ServedServiceTier>,
    /// Exact usage, when the gateway reported it.
    pub billing: Option<Billing>,
    /// What the provider said the turn spent, as far as it said anything.
    ///
    /// Separate from `billing`: a turn can report its token counts and still
    /// have no priced record, because a price needs a timestamp, a resolved
    /// model and a cost that the counts alone do not carry.
    pub usage: ProviderUsage,
    /// Generation or resolved-model metadata was malformed or self-contradicting.
    pub generation_metadata_invalid: bool,
    /// An earlier delivery may have billed outside this generation identity.
    pub delivery_ambiguous: bool,
    /// A fault the payload decoder found in the provider-executed results.
    pub provider_result_fault: Option<ProviderResultFault>,
    /// Why the provider turn failed, when the failure said.
    pub provider_failure_cause: Option<ProviderFailureCause>,
    /// Detail for a provider-reported failure, for the user rather than the model.
    pub provider_failure_detail: Option<String>,
    /// The provider's own response items, to hand back on the next request of
    /// this turn. Opaque to the runtime, and meaningful only to the route that wrote it.
    pub provider_state_json: Option<String>,
    /// Why the provider stopped. Absent means the stream ended without saying,
    /// which is an interruption rather than a completion.
    pub finish_reason: Option<FinishReason>,
}

/// What happened to a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// The turn ended the way it said it would.
    Completed,
    /// Output hit the token ceiling, so the answer is cut off.
    LengthLimited,
    /// The stream ended without a finish reason.
    Interrupted,
    /// The provider refused or errored.
    ProviderFailure,
    /// The finish reason and the payload contradict each other.
    InvalidCompletion,
}

/// Which identifier of a tool call a conversation record could not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityField {
    /// The id the call settled under.
    Id,
    /// The tool the call named.
    Name,
    /// The id the call was first announced under.
    ProvisionalId,
}

impl IdentityField {
    /// The wire spelling, which is what a message about the field names.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Name => "name",
            Self::ProvisionalId => "provisional_id",
        }
    }
}

/// Whether a completion's tool calls may be run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAdmission {
    /// Every call is accounted for and may be dispatched.
    Admitted,
    /// The payload decoder reported a fault in the provider-executed results.
    RejectedProviderResult(ProviderResultFault),
    /// A provider-executed call carried arguments that are not one complete
    /// JSON document.
    RejectedProviderArguments,
    /// Two calls in one completion claim the same id.
    RejectedDuplicateIdentity,
    /// A call named itself at a length no conversation record can hold, so
    /// running it would produce history that cannot be written back.
    RejectedUnstorableIdentity(IdentityField),
}

impl ProviderCompletion {
    /// Classifies what happened to the turn.
    ///
    /// A finish reason that promises tool calls without carrying any, or a
    /// terminal reason carrying local calls the runtime was never asked to run, is
    /// invalid rather than complete: the provider described a turn that is not
    /// the turn it sent.
    #[must_use]
    pub fn disposition(&self) -> Disposition {
        let Some(finish_reason) = &self.finish_reason else {
            return Disposition::Interrupted;
        };
        match finish_reason {
            FinishReason::ProviderError | FinishReason::ContentFilter => Disposition::ProviderFailure,
            FinishReason::Length => Disposition::LengthLimited,
            FinishReason::ToolCalls => {
                if self.tool_calls.is_empty() {
                    Disposition::InvalidCompletion
                } else {
                    Disposition::Completed
                }
            }
            FinishReason::Stop => {
                if self.tool_calls.is_empty() || self.all_tool_calls_provider_executed() {
                    Disposition::Completed
                } else {
                    Disposition::InvalidCompletion
                }
            }
            FinishReason::Other => {
                if self.tool_calls.is_empty() {
                    Disposition::Completed
                } else {
                    Disposition::InvalidCompletion
                }
            }
        }
    }

    /// Whether every call was already run by the provider, so a terminal finish
    /// reason alongside them is coherent.
    ///
    /// An empty list is not "all", because the question being asked is whether
    /// there is provider-side work that explains a `stop`.
    #[must_use]
    pub fn all_tool_calls_provider_executed(&self) -> bool {
        !self.tool_calls.is_empty()
            && self
                .tool_calls
                .iter()
                .all(|call| matches!(call.provenance, Provenance::ProviderExecuted { .. }))
    }

    /// Whether the provider has already both spoken and done everything it asked
    /// for, leaving the runtime nothing to run and nothing to wait for.
    ///
    /// The three conditions travel together on purpose: a `stop` with no words
    /// is not the provider ending the turn on an answer, and a `stop` alongside
    /// a call the runtime still owes is not the provider having finished at all.
    #[must_use]
    pub fn is_terminal_provider_executed(&self) -> bool {
        self.finish_reason == Some(FinishReason::Stop)
            && self.content.as_ref().is_some_and(|content| !content.is_empty())
            && self.all_tool_calls_provider_executed()
    }

    /// Decides whether the tool calls in this completion may be dispatched.
    ///
    /// Malformed arguments are fatal only for a provider-executed call, whose
    /// result is already computed and therefore already wrong. A local call with
    /// unparseable arguments is admitted on purpose: dispatch turns it into a
    /// tool error the model can read and correct, which is a better turn than a
    /// silently dropped call.
    #[must_use]
    pub fn tool_admission(&self) -> ToolAdmission {
        if let Some(fault) = self.provider_result_fault {
            return ToolAdmission::RejectedProviderResult(fault);
        }
        if self.has_duplicate_identity() {
            return ToolAdmission::RejectedDuplicateIdentity;
        }
        if let Some(field) = self.unstorable_identity() {
            return ToolAdmission::RejectedUnstorableIdentity(field);
        }
        if self.tool_calls.iter().any(|call| {
            matches!(call.provenance, Provenance::ProviderExecuted { .. }) && !call.arguments_are_wellformed()
        }) {
            return ToolAdmission::RejectedProviderArguments;
        }
        ToolAdmission::Admitted
    }

    /// Whether the agent loop should dispatch tools and take another turn.
    ///
    /// Three conditions, deliberately in one place: the turn has to have
    /// completed coherently, its calls have to be admissible, and at least one
    /// of them has to be the runtime's to run. Split across call sites, this is where a
    /// caller checks two of the three and dispatches a payload the third would
    /// have refused.
    #[must_use]
    pub fn wants_tool_dispatch(&self) -> bool {
        self.disposition() == Disposition::Completed
            && self.tool_admission() == ToolAdmission::Admitted
            && self
                .tool_calls
                .iter()
                .any(|call| matches!(call.provenance, Provenance::Local))
    }

    fn has_duplicate_identity(&self) -> bool {
        self.tool_calls
            .iter()
            .enumerate()
            .any(|(index, call)| self.tool_calls[..index].iter().any(|prior| prior.id == call.id))
    }

    /// The first identifier a conversation record could not hold, if any.
    fn unstorable_identity(&self) -> Option<IdentityField> {
        self.tool_calls.iter().find_map(|call| {
            if !storable(call.id.as_str()) {
                return Some(IdentityField::Id);
            }
            if !storable(call.name.as_str()) {
                return Some(IdentityField::Name);
            }
            match &call.provisional_id {
                Some(provisional) if !storable(provisional.as_str()) => Some(IdentityField::ProvisionalId),
                _ => None,
            }
        })
    }
}

fn storable(identity: &str) -> bool {
    identity.len() <= MAX_CONVERSATION_IDENTITY_BYTES
}

#[cfg(test)]
mod tests;
