/// A command that cannot be built because it violates the evaluation binding contract.
///
/// The display text is the fixed `EvaluationBindingCommandInvalidError` message; the field name
/// is kept for logs and tests only.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("The command violates the evaluation binding contract.")]
pub struct CommandInvalidError {
    pub field: &'static str,
}

/// The fault messages in `proto/trogonai/evaluation/bindings/v1alpha1/faults.proto`
/// disclose neither the rubric nor a matched term or finding.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BindRubricInputError {
    #[error(transparent)]
    Invalid(#[from] CommandInvalidError),
    #[error("The rubric version named by the binding does not exist or its rubric is retired.")]
    RubricVersionNotFound,
    #[error("The judge must be distinct from every agent it evaluates.")]
    JudgeMatchesSubject,
}

/// A result that fails its contract or the dispatcher-provided finding checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RecordEvaluationResultInputError {
    #[error(transparent)]
    Invalid(#[from] CommandInvalidError),
    #[error("A finding names a surface the evaluated revision does not allow a candidate to edit.")]
    FindingOutsideEditableSurface,
    #[error("A finding matches vocabulary its rubric version withholds.")]
    FindingMatchesWithheldVocabulary,
}

/// Refusals that depend on the current binding stream.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum EvaluationBindingDecideError {
    #[error("The evaluation binding already exists.")]
    AlreadyExists,
    #[error("The evaluation binding does not exist or is unbound.")]
    NotFound,
    #[error("The evaluation result has already been recorded.")]
    ResultAlreadyRecorded,
}

/// A persisted event the fold cannot apply.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum EvaluationBindingEvolveError {
    #[error("evaluation binding event envelope carried no event")]
    MissingEvent,
    #[error("evaluation binding event is missing '{field}'")]
    MissingField { field: &'static str },
    #[error("evaluation binding event has an invalid '{field}'")]
    InvalidField { field: &'static str },
    #[error("evaluation binding event references a different binding")]
    WrongBinding,
    #[error("rubric was bound to a stream that already has a binding")]
    BoundTwice,
    #[error("rubric was unbound without an active binding")]
    UnboundWithoutActiveBinding,
    #[error("evaluation result was recorded without an active binding")]
    RecordedWithoutActiveBinding,
    #[error("evaluation result '{0}' was recorded twice")]
    ResultRecordedTwice(String),
}
