use crate::binding::{checked_binding_id, judge_is_subject};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_proto::evaluation::bindings::v1alpha1::{self as v1, EvaluationBinding};

use crate::error::{CommandInvalidError, EvaluationBindingDecideError};
use crate::facts::{JudgeScope, RubricVersionStanding};
use crate::state::{BindingStatus, EvaluationBindingState};

/// Binds a rubric version to a subject and a judge.
///
/// `rubric_version` and `judge_scope` are proven inputs: the rubric stream and the hierarchy are
/// read by the dispatcher, never by this decider.
#[derive(Clone, Debug, PartialEq)]
pub struct BindRubric {
    binding_id: String,
    binding: EvaluationBinding,
    rubric_version: RubricVersionStanding,
    judge_scope: JudgeScope,
}

impl BindRubric {
    pub fn new(
        command: v1::BindRubric,
        rubric_version: RubricVersionStanding,
        judge_scope: JudgeScope,
    ) -> Result<Self, CommandInvalidError> {
        let binding = command
            .binding
            .into_option()
            .ok_or(CommandInvalidError { field: "binding" })?;
        let binding_id = checked_binding_id(&binding)?.to_owned();

        Ok(Self {
            binding_id,
            binding,
            rubric_version,
            judge_scope,
        })
    }

    pub fn binding_id(&self) -> &str {
        &self.binding_id
    }
}

impl Decider for BindRubric {
    type StreamId = str;
    type State = EvaluationBindingState;
    type Event = v1::EvaluationBindingEvent;
    type DecideError = EvaluationBindingDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.binding_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if !matches!(state.status(), BindingStatus::Missing) {
            return Err(EvaluationBindingDecideError::AlreadyExists);
        }
        if command.rubric_version != RubricVersionStanding::Available {
            return Err(EvaluationBindingDecideError::RubricVersionNotFound);
        }
        if judge_is_subject(&command.binding) || command.judge_scope == JudgeScope::InsideSubject {
            return Err(EvaluationBindingDecideError::JudgeMatchesSubject);
        }

        Ok(Decision::event(v1::EvaluationBindingEvent {
            event: Some(
                v1::RubricBound {
                    binding: command.binding.clone().into(),
                }
                .into(),
            ),
        }))
    }
}

#[cfg(test)]
mod tests;
