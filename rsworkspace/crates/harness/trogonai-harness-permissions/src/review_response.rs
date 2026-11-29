//! Reading what a reviewer model answered, and refusing anything else.

use trogonai_harness_contracts::schema::{Fields, JsonType, ObjectSchema, Property, PropertyValue};
use trogonai_harness_contracts::tool::{PermissionTarget, ToolRisk, ToolSpec};
use trogonai_harness_types::chat::ArgumentIntegrity;
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::{FinishReason, ToolName};

use crate::classification::{Decision, Rationale, Risk, Verdict};

mod constants;
pub use constants::{FALLBACK_RATIONALE, TOOL_NAME};

/// What the host does after reading a review outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostDisposition {
    /// The reviewer cleared the action.
    Clear,
    /// The reviewer returned a safety caution.
    Caution,
    /// No usable review was produced.
    Unavailable,
}

/// Why a review could not be read as a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InvalidReason {
    /// No automatic reviewer was configured.
    ReviewerUnconfigured,
    /// An override was registered without its context.
    OverrideContextMissing,
    /// An override returned an error.
    OverrideFailed,
    /// No transport was configured.
    TransportUnconfigured,
    /// The turn could not be reviewed.
    InvalidContext,
    /// Composing the question timed out.
    ConstructionTimedOut,
    /// Composing the question failed.
    ConstructionFailed,
    /// The transport call failed.
    TransportCallFailed,
    /// The transport failed transiently.
    TransportTransient,
    /// The transport failed permanently.
    TransportPermanent,
    /// The transport timed out.
    TransportTimedOut,
    /// The turn's review budget was exhausted.
    TurnReviewBudgetExhausted,
    /// A provider was registered without its context.
    ProviderContextMissing,
    /// The provider failed.
    ProviderFailed,
    /// The completion carried prose beside the tool call.
    CompletionText,
    /// The completion carried the wrong number of tool calls.
    CompletionToolCallCount,
    /// The completion called the wrong tool.
    CompletionToolName,
    /// The completion's arguments were truncated or malformed on the wire.
    CompletionArgumentIntegrity,
    /// The arguments were not JSON.
    ArgumentsJson,
    /// The arguments were not the expected object shape.
    ArgumentsShape,
    /// The decision field was missing or not clear/caution.
    ArgumentsDecision,
}

impl InvalidReason {
    /// Whether a malformed completion may be retried once on the same deadline.
    #[must_use]
    pub const fn is_malformed_completion(self) -> bool {
        matches!(
            self,
            Self::CompletionText
                | Self::CompletionToolCallCount
                | Self::CompletionToolName
                | Self::CompletionArgumentIntegrity
                | Self::ArgumentsJson
                | Self::ArgumentsShape
                | Self::ArgumentsDecision
        )
    }
}

/// What reading one review produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseOutcome {
    /// A complete verdict.
    Valid(Verdict),
    /// Evidence was incomplete, so no review was attempted.
    EvidenceIncomplete,
    /// The review failed for a named reason.
    Invalid(InvalidReason),
}

impl ParseOutcome {
    /// Whether a verdict was read successfully.
    #[must_use]
    pub fn verdict(&self) -> Option<&Verdict> {
        match self {
            Self::Valid(verdict) => Some(verdict),
            Self::EvidenceIncomplete | Self::Invalid(_) => None,
        }
    }
}

/// Reduces a parse outcome to what the host acts on.
#[must_use]
pub const fn host_disposition(outcome: &ParseOutcome) -> HostDisposition {
    match outcome {
        ParseOutcome::Valid(verdict) => match verdict.decision {
            Decision::Clear => HostDisposition::Clear,
            Decision::Caution => HostDisposition::Caution,
        },
        ParseOutcome::EvidenceIncomplete | ParseOutcome::Invalid(_) => HostDisposition::Unavailable,
    }
}

/// The one tool a reviewer is advertised, as the request advertises it.
///
/// # Panics
///
/// Panics if the tool's own name is not a name, which is a name written here.
#[must_use]
pub fn decision_tool() -> ToolSpec {
    ToolSpec {
        name: ToolName::new(TOOL_NAME).expect("the reviewer's tool is named"),
        description: "Return bounded safety advice for one exact trogonai action.".to_owned(),
        input_schema: verdict_schema().to_json(),
        risk: ToolRisk::ReadOnly,
        permission_target: PermissionTarget::ToolName,
    }
}

/// The answer shape a reviewer is asked for.
#[must_use]
pub fn verdict_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![
            Property::new(
                "decision",
                PropertyValue::one_of(JsonType::String, Decision::EVERY.map(Decision::as_str)),
            )
            .described("Clear this exact action, or return a safety caution."),
            Property::new("rationale", PropertyValue::of(JsonType::String))
                .described("Optional brief reason without secrets or raw file contents."),
        ],
        required: ["decision"].iter().map(|name| (*name).to_owned()).collect(),
        additional_properties: Some(false),
        ..Fields::default()
    })
}

/// Reads a reviewer's turn, or refuses it with a reason.
#[must_use]
pub fn parse_completion(completion: &ProviderCompletion) -> ParseOutcome {
    // A verdict cut off at the output limit may be missing what it went on to
    // say, even when what arrived happens to parse.
    if completion.finish_reason == Some(FinishReason::Length) {
        return ParseOutcome::Invalid(InvalidReason::CompletionArgumentIntegrity);
    }
    if completion.tool_calls.len() != 1 {
        if completion.tool_calls.is_empty()
            && let Some(content) = &completion.content
            && !trimmed_is_empty(content)
        {
            return ParseOutcome::Invalid(InvalidReason::CompletionText);
        }
        return ParseOutcome::Invalid(InvalidReason::CompletionToolCallCount);
    }
    let call = &completion.tool_calls[0];
    if call.name.as_str() != TOOL_NAME {
        return ParseOutcome::Invalid(InvalidReason::CompletionToolName);
    }
    if call.argument_integrity() != ArgumentIntegrity::Valid {
        return ParseOutcome::Invalid(InvalidReason::CompletionArgumentIntegrity);
    }
    parse_arguments(&call.arguments_json)
}

/// Reads the reviewer's arguments, or refuses them with a reason.
#[must_use]
pub fn parse_arguments(arguments_json: &str) -> ParseOutcome {
    let parsed: serde_json::Value = match serde_json::from_str(arguments_json) {
        Ok(value) => value,
        Err(_) => return ParseOutcome::Invalid(InvalidReason::ArgumentsJson),
    };
    let Some(object) = parsed.as_object() else {
        return ParseOutcome::Invalid(InvalidReason::ArgumentsShape);
    };

    let Some(decision_value) = object.get("decision") else {
        return ParseOutcome::Invalid(InvalidReason::ArgumentsDecision);
    };
    let Some(decision_name) = decision_value.as_str() else {
        return ParseOutcome::Invalid(InvalidReason::ArgumentsDecision);
    };
    let Some(decision) = Decision::from_wire(decision_name) else {
        return ParseOutcome::Invalid(InvalidReason::ArgumentsDecision);
    };

    let rationale = normalized_rationale(object.get("rationale"));
    ParseOutcome::Valid(Verdict {
        risk: if decision == Decision::Clear {
            Risk::Low
        } else {
            Risk::High
        },
        decision,
        rationale,
    })
}

/// Accepts a rationale from the reviewer, or substitutes the fallback.
fn normalized_rationale(value: Option<&serde_json::Value>) -> Rationale {
    let text = match value {
        Some(serde_json::Value::String(text)) => text.as_str(),
        Some(_) | None => return Rationale::parse(FALLBACK_RATIONALE).expect("the fallback fits"),
    };
    if text.is_empty() || std::str::from_utf8(text.as_bytes()).is_err() {
        return Rationale::parse(FALLBACK_RATIONALE).expect("the fallback fits");
    }
    Rationale::parse(trogonai_harness_text::boundary::prefix_by_bytes(
        text,
        crate::classification::MAX_RATIONALE_BYTES,
    ))
    .unwrap_or_else(|_| Rationale::parse(FALLBACK_RATIONALE).expect("the fallback fits"))
}

fn trimmed_is_empty(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
}

#[cfg(test)]
mod tests;
