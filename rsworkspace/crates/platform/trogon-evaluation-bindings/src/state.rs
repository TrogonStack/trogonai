use std::collections::BTreeSet;

use trogon_decider::{Evolve, Terminal, TerminalCheck};
use trogonai_evaluation_proto::bindings::v1alpha1::EvaluationBindingEvent;
use trogonai_evaluation_proto::bindings::{EvaluationBindingEventCase, v1alpha1::EvaluationBinding};

use crate::binding::{checked_binding_id, judge_is_subject};
use crate::error::EvaluationBindingEvolveError;

/// Where the binding is in its life. A binding is immutable once bound, so there is no state in
/// which it was edited, only bound and then unbound.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum BindingStatus {
    #[default]
    Missing,
    Bound(EvaluationBinding),
    Unbound,
}

/// Fold of one binding stream: its life and the ids of the results already recorded on it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EvaluationBindingState {
    status: BindingStatus,
    recorded_results: BTreeSet<String>,
}

impl EvaluationBindingState {
    pub fn status(&self) -> &BindingStatus {
        &self.status
    }

    pub fn recorded_results(&self) -> &BTreeSet<String> {
        &self.recorded_results
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvaluationBindingTerminalReason {
    Unbound,
}

impl Terminal for EvaluationBindingState {
    type Reason = EvaluationBindingTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        match state.status {
            BindingStatus::Unbound => Some(EvaluationBindingTerminalReason::Unbound),
            BindingStatus::Missing | BindingStatus::Bound(_) => None,
        }
    }
}

impl Evolve<EvaluationBindingEvent> for EvaluationBindingState {
    type Error = EvaluationBindingEvolveError;

    fn evolve(self, event: &EvaluationBindingEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        let event = event.event.as_ref().ok_or(EvaluationBindingEvolveError::MissingEvent)?;

        match event {
            EvaluationBindingEventCase::RubricBound(bound) => {
                if state.status != BindingStatus::Missing {
                    return Err(EvaluationBindingEvolveError::BoundTwice);
                }
                let binding = bound
                    .binding
                    .as_option()
                    .ok_or(EvaluationBindingEvolveError::MissingField { field: "binding" })?;
                checked_binding_id(binding)
                    .map_err(|error| EvaluationBindingEvolveError::InvalidField { field: error.field })?;
                if judge_is_subject(binding) {
                    return Err(EvaluationBindingEvolveError::InvalidField { field: "binding.judge" });
                }
                state.status = BindingStatus::Bound(binding.clone());
            }
            EvaluationBindingEventCase::RubricUnbound(unbound) => {
                let BindingStatus::Bound(binding) = &state.status else {
                    return Err(EvaluationBindingEvolveError::UnboundWithoutActiveBinding);
                };
                if binding.binding_id != unbound.binding_id {
                    return Err(EvaluationBindingEvolveError::WrongBinding);
                }
                state.status = BindingStatus::Unbound;
            }
            EvaluationBindingEventCase::EvaluationResultRecorded(recorded) => {
                let BindingStatus::Bound(binding) = &state.status else {
                    return Err(EvaluationBindingEvolveError::RecordedWithoutActiveBinding);
                };
                if binding.binding_id != recorded.binding_id {
                    return Err(EvaluationBindingEvolveError::WrongBinding);
                }
                let id =
                    recorded
                        .evaluation_result_id
                        .as_option()
                        .ok_or(EvaluationBindingEvolveError::MissingField {
                            field: "evaluation_result_id",
                        })?;
                if id.value.is_empty() {
                    return Err(EvaluationBindingEvolveError::InvalidField {
                        field: "evaluation_result_id",
                    });
                }
                if !state.recorded_results.insert(id.value.clone()) {
                    return Err(EvaluationBindingEvolveError::ResultRecordedTwice(id.value.clone()));
                }
            }
        }

        Ok(state)
    }
}

#[cfg(test)]
mod tests;
