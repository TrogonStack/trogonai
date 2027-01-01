use crate::error::CommandInvalidError;
use trogonai_evaluation_proto::bindings::v1alpha1::EvaluationBinding;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::__buffa::oneof::policy_subject::Subject;

pub(super) fn checked_binding_id(binding: &EvaluationBinding) -> Result<&str, CommandInvalidError> {
    let binding_id = binding
        .binding_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|value| !value.is_empty())
        .ok_or(CommandInvalidError {
            field: "binding.binding_id",
        })?;
    let rubric_ref = binding.rubric_version_ref.as_option().ok_or(CommandInvalidError {
        field: "binding.rubric_version_ref",
    })?;
    if rubric_ref.version.is_empty() || rubric_ref.rubric_id.as_option().is_none_or(|id| id.value.is_empty()) {
        return Err(CommandInvalidError {
            field: "binding.rubric_version_ref",
        });
    }
    match binding.subject.as_option().and_then(|subject| subject.subject.as_ref()) {
        Some(Subject::AgentId(id)) if !id.value.is_empty() => {}
        Some(Subject::Node(id)) if !id.value.is_empty() => {}
        _ => {
            return Err(CommandInvalidError {
                field: "binding.subject",
            });
        }
    }
    if binding.judge.as_option().is_none_or(|judge| judge.value.is_empty()) {
        return Err(CommandInvalidError { field: "binding.judge" });
    }

    Ok(binding_id)
}

pub(super) fn judge_is_subject(binding: &EvaluationBinding) -> bool {
    let judge = binding.judge.as_option().map(|judge| judge.value.as_str());
    let subject = binding.subject.as_option().and_then(|subject| subject.subject.as_ref());
    match (subject, judge) {
        (Some(Subject::AgentId(subject)), Some(judge)) => subject.value == judge,
        _ => false,
    }
}
