//! Deciders for the evaluation bindings stream (ADR 0072).
//!
//! One stream per `EvaluationBindingId` holds `RubricBound`, `RubricUnbound`, and
//! `EvaluationResultRecorded`. Three commands drive it: [`BindRubric`], [`UnbindRubric`], and
//! [`RecordEvaluationResult`].
//!
//! The rubric stream, the evaluated revision's editable surface, and a rubric version's withheld
//! vocabulary live outside this stream. The dispatcher supplies these [`facts`] to the command
//! constructors (ADR 0024). Each decision then depends only on the command and its binding stream.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod bind_rubric;
mod binding;
mod constants;
mod error;
pub mod facts;
mod record_evaluation_result;
mod state;
mod surface;
mod unbind_rubric;

#[cfg(test)]
mod fixtures;

pub use bind_rubric::BindRubric;
pub use error::{
    BindRubricInputError, CommandInvalidError, EvaluationBindingDecideError, EvaluationBindingEvolveError,
    RecordEvaluationResultInputError,
};
pub use facts::{FindingEvidence, JudgeScope, RubricVersionStanding, WithheldVocabularyScreen};
pub use record_evaluation_result::RecordEvaluationResult;
pub use state::{BindingStatus, EvaluationBindingState, EvaluationBindingTerminalReason};
pub use unbind_rubric::UnbindRubric;
