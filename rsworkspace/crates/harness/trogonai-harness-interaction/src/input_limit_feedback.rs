//! One visible response to a run of edits rejected by an input limit.

use crate::constants::DECISION_LIMIT;
use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_input::{Owner, RejectionNotice};
use trogonai_harness_types::{NoticeTone, SemanticNotice};

/// Which part of the interactive surface must reflect the rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputLimitSurface {
    /// The prompt composer at the bottom of the screen.
    Footer,
    /// A question or approval dialog.
    Modal,
}

/// Effects produced when an edit exceeds an input limit.
pub trait InputLimitFeedbackSink {
    /// A failure while recording a domain notice.
    type Error;

    /// Marks a surface for rendering.
    fn request_render(&mut self, surface: InputLimitSurface);

    /// Records the semantic notice shown to the person.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the notice cannot be recorded.
    fn write_domain_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;
}

/// Reports an edit that was not applied because it exceeded an input limit.
///
/// Repeated rejections for the same owner are traced but do not request
/// another render or write another notice. If writing the first notice fails,
/// the episode is cleared so a later attempt can report it.
///
/// # Errors
///
/// Returns the sink's error when its domain notice cannot be recorded.
pub fn report<S: InputLimitFeedbackSink>(
    tracer: &Tracer,
    rejection: &mut RejectionNotice,
    sink: &mut S,
    owner: Owner,
    attempted_bytes: usize,
) -> Result<(), S::Error> {
    let (owner_name, boundary, surface, body) = match owner {
        Owner::Composer => (
            "composer",
            "prompt_resource",
            InputLimitSurface::Footer,
            "That edit exceeds the local prompt safety limit and was not applied.",
        ),
        Owner::QuestionFreeform => (
            "question_freeform",
            "decision_input",
            InputLimitSurface::Modal,
            DECISION_LIMIT,
        ),
        Owner::ApprovalAmendment => (
            "approval_amendment",
            "decision_input",
            InputLimitSurface::Modal,
            DECISION_LIMIT,
        ),
    };
    trace_log!(
        tracer,
        "input",
        "edit rejected owner={owner_name} bytes={attempted_bytes} boundary={boundary} reason=input_limit",
    );

    if !rejection.begin(owner) {
        return Ok(());
    }

    sink.request_render(surface);
    if let Err(error) = sink.write_domain_notice(SemanticNotice::new("input", NoticeTone::Error, body)) {
        rejection.clear();
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
