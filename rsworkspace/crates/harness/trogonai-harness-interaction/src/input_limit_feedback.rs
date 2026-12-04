//! One visible response to a run of edits rejected by an input limit.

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
    trace_log!(
        tracer,
        "input",
        "edit rejected owner={} bytes={} boundary={} reason=input_limit",
        owner_name(owner),
        attempted_bytes,
        boundary_name(owner),
    );

    if !rejection.begin(owner) {
        return Ok(());
    }

    sink.request_render(surface(owner));
    if let Err(error) = sink.write_domain_notice(notice(owner)) {
        rejection.clear();
        return Err(error);
    }
    Ok(())
}

const fn owner_name(owner: Owner) -> &'static str {
    match owner {
        Owner::Composer => "composer",
        Owner::QuestionFreeform => "question_freeform",
        Owner::ApprovalAmendment => "approval_amendment",
    }
}

const fn boundary_name(owner: Owner) -> &'static str {
    match owner {
        Owner::Composer => "prompt_resource",
        Owner::QuestionFreeform | Owner::ApprovalAmendment => "decision_input",
    }
}

const fn surface(owner: Owner) -> InputLimitSurface {
    match owner {
        Owner::Composer => InputLimitSurface::Footer,
        Owner::QuestionFreeform | Owner::ApprovalAmendment => InputLimitSurface::Modal,
    }
}

fn notice(owner: Owner) -> SemanticNotice {
    let body = match owner {
        Owner::Composer => "That edit exceeds the local prompt safety limit and was not applied.",
        Owner::QuestionFreeform | Owner::ApprovalAmendment => "That edit exceeds the input limit and was not applied.",
    };
    SemanticNotice::new("input", NoticeTone::Error, body)
}

#[cfg(test)]
mod tests;
