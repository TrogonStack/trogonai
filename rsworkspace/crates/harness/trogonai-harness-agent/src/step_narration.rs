//! What a step that ran tools shows a person before its rows start.
//!
//! A model that narrates as it works leaves a person able to follow the turn. A
//! model that runs tool after tool in silence does not, and a turn that then
//! ends on nothing at all leaves nobody able to say what it did. The count of
//! silent steps lives in [`SilentSteps`]; what a step shows and what the turn
//! asks for once the silence has run long enough live here.

use trogonai_harness_host::Tracer;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::{ToolActivityKind, ToolCall};

use crate::loop_state::{SUMMARIZE_WHAT_YOU_DID, SilentSteps};
use crate::runtime_deps::{TextEmission, TextEmitter};
use crate::tool_batch::TurnSuffix;
use crate::tool_presentation::activity_kind_for_call;

use crate::constants::AGENT_TRACE_SCOPE;

/// Closes what a step said before its own calls start running.
///
/// A step that said something is given a break after it, so what it said does not run into the
/// rows of the calls it is about to make; a step whose first call asks the person a question is
/// not, because the question draws its own prompt and a blank line above it reads as part of
/// the question.
pub async fn close_step_narration(
    text: &dyn TextEmitter,
    registry: &Registry,
    silent: &mut SilentSteps,
    spoke: bool,
    calls: &[ToolCall],
) {
    silent.stepped(spoke);
    if !spoke {
        return;
    }
    let asks = calls
        .first()
        .is_some_and(|call| activity_kind_for_call(registry, call) == ToolActivityKind::Ask);
    if !asks {
        text.push_text(TextEmission::AssistantRendered("\n".to_owned())).await;
    }
}

/// Asks the model to account for the steps it ran without saying anything.
///
/// The step the model just finished goes into the suffix as it was, so the
/// request reads as a reply to it rather than as a question about nothing.
pub fn append_account_request(tracer: &Tracer, suffix: &mut TurnSuffix<'_>, silent: SilentSteps, said: Option<String>) {
    trogonai_harness_host::trace_log!(
        tracer,
        AGENT_TRACE_SCOPE,
        "injecting continuation after {} silent tool steps",
        silent.run()
    );
    suffix.append_assistant_step(said, Vec::new());
    suffix.append_user_continuation(SUMMARIZE_WHAT_YOU_DID);
}

#[cfg(test)]
mod tests;
