//! What the running turn answers about a call being classified, and what it
//! reads back out of the answer.
//!
//! Reading a classification back is here for the same reason. The turn asks
//! whether a candidate settled its own entries, whether a prepared change is
//! still about the entry the classification found, and whether the workspace
//! moved since. None of those are decisions: they are the turn looking at what
//! it already has.

use std::borrow::Cow;

use async_trait::async_trait;
use trogonai_harness_contracts::TargetEntryKind;
use trogonai_harness_tooling::mutation_call::PreparedFileMutationCall;
use trogonai_harness_types::ToolCall;

use crate::runtime_deps::{ToolAvailability, ToolCallValidation, ToolCallValidator, ToolInquiryFailedError};
use crate::tool_admission::{registered_tool_validation_failure, tool_availability_failure};
use crate::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};
use crate::tool_preparation::{
    CallClassifier, CallbackTerminal, Candidate, CandidateKind, ClassifierError, Preparation, PreparationConfig,
    PreparedCalls, Terminal, ToolStatus, applicable_targets_fresh,
};

impl From<ToolExecutionStatus> for ToolStatus {
    fn from(status: ToolExecutionStatus) -> Self {
        match status {
            ToolExecutionStatus::Success => Self::Success,
            ToolExecutionStatus::Failure => Self::Failure,
        }
    }
}

impl From<ToolInquiryFailedError> for ClassifierError {
    fn from(failed: ToolInquiryFailedError) -> Self {
        Self(failed.to_string())
    }
}

/// The questions about a call that only a running turn can answer.
#[derive(Clone, Copy)]
pub struct RuntimeClassifier<'turn> {
    validator: Option<&'turn dyn ToolCallValidator>,
    availability: Option<&'turn dyn ToolAvailability>,
}

impl<'turn> RuntimeClassifier<'turn> {
    /// A classifier that asks these two, when the turn has them.
    #[must_use]
    pub const fn new(
        validator: Option<&'turn dyn ToolCallValidator>,
        availability: Option<&'turn dyn ToolAvailability>,
    ) -> Self {
        Self {
            validator,
            availability,
        }
    }
}

#[async_trait(?Send)]
impl CallClassifier for RuntimeClassifier<'_> {
    async fn validation(&self, call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        Ok(registered_tool_validation_failure(self.validator, call)
            .await?
            .map(callback_terminal))
    }

    async fn availability(&self, call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        Ok(tool_availability_failure(self.availability, call)
            .await?
            .map(callback_terminal))
    }

    async fn deferred_dynamic(&self, call: &ToolCall) -> Result<bool, ClassifierError> {
        let Some(validator) = self.validator else {
            return Ok(false);
        };
        Ok(match validator.validate(call).await? {
            ToolCallValidation::NotRegistered => false,
            ToolCallValidation::Valid | ToolCallValidation::Failure(_) => true,
        })
    }
}

/// The classifier's answer, said the way a classification says it.
fn callback_terminal(execution: ToolExecutionResult) -> CallbackTerminal {
    CallbackTerminal {
        model_output: execution.model_output,
        status: execution.status.into(),
    }
}

/// What the model is told about a call that was over before anything ran it.
#[must_use]
pub fn prepared_terminal_model_output<'terminal>(
    call: &ToolCall,
    terminal: &'terminal Terminal,
) -> Cow<'terminal, str> {
    terminal.model_output.as_deref().map_or_else(
        || Cow::Owned(format!("Unsupported tool: {}", call.name.as_str())),
        Cow::Borrowed,
    )
}

/// Whether a candidate settled its own entries.
///
/// A candidate that could not is the turn's signal to settle them the way it
/// did before classification existed.
#[must_use]
pub const fn candidate_classification_complete(candidate: &Candidate) -> bool {
    !matches!(candidate.kind, CandidateKind::LegacyTargetResolution)
}

/// What a call's classification settles before the turn tries to run it.
#[derive(Debug)]
pub enum ClassifiedOutcome {
    /// It is already over, and this is what the model is told.
    ///
    /// Boxed because it dwarfs the two arms that say the call still has to run,
    /// which are the two every step reads for most of its calls.
    Over(Box<ToolExecutionResult>),
    /// It runs, and its classification already answered what the turn would ask.
    RunsUnasked,
    /// It runs, and the turn still has to ask whether it can.
    RunsAfterAsking,
}

impl ClassifiedOutcome {
    /// What the classification of one call leaves the turn to do about it.
    ///
    /// A candidate that settled its own entries was asked everything during
    /// preparation, so asking again would only spend the same answers twice. A
    /// call nothing classified, and a candidate that could not settle its own
    /// entries, are both still owed those questions.
    #[must_use]
    pub fn of(call: &ToolCall, preparation: Option<&Preparation>) -> Self {
        match preparation {
            None => Self::RunsAfterAsking,
            Some(Preparation::Candidate(candidate)) => {
                if candidate_classification_complete(candidate) {
                    Self::RunsUnasked
                } else {
                    Self::RunsAfterAsking
                }
            }
            Some(Preparation::Terminal(terminal)) => {
                let model_output = prepared_terminal_model_output(call, terminal).into_owned();
                Self::Over(Box::new(match terminal.status {
                    ToolStatus::Success => ToolExecutionResult::success(model_output),
                    ToolStatus::Failure => ToolExecutionResult::failure(model_output),
                }))
            }
        }
    }
}

/// Whether a prepared change to a file is about the entry its call was
/// classified as being about.
///
/// Asked before the prepared change is used in place of the classification: a
/// mismatch means the two are about different entries, and the classification
/// is the one the rest of the turn was built on.
#[must_use]
pub fn file_mutation_target_matches(preparation: Option<&Preparation>, prepared: &PreparedFileMutationCall) -> bool {
    let Some(Preparation::Candidate(candidate)) = preparation else {
        return false;
    };
    candidate.kind == CandidateKind::Registered
        && match candidate.applicable_targets.as_slice() {
            [target] => target.kind == TargetEntryKind::File && target.path == prepared.target_path(),
            _ => false,
        }
}

/// Whether the entries one classified call was prepared with are still the
/// entries it names.
///
/// A call nothing classified and a call that is already over are both fresh:
/// neither carries entries anybody gathered context for.
pub async fn preparation_targets_fresh(
    call: &ToolCall,
    preparation: Option<&Preparation>,
    config: &PreparationConfig<'_>,
) -> bool {
    match preparation {
        None | Some(Preparation::Terminal(_)) => true,
        Some(Preparation::Candidate(candidate)) => applicable_targets_fresh(call, candidate, config).await,
    }
}

/// Whether every classified call of a run is still about the entries it was
/// prepared with.
///
/// The batch already holds both, so a run within it is named by where it starts rather than by
/// slicing the classifications alongside the calls.
pub async fn batch_targets_fresh(
    calls: &[ToolCall],
    prepared: &PreparedCalls,
    from: usize,
    config: &PreparationConfig<'_>,
) -> bool {
    for (offset, call) in calls.iter().enumerate() {
        if !preparation_targets_fresh(call, prepared.get(from + offset), config).await {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests;
