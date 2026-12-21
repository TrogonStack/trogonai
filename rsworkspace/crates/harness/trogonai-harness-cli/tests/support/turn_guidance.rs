//! A user prompt as a provider receives it.

#![allow(dead_code)]

use trogonai_harness_agent::builtin_prompt;
use trogonai_harness_agent::runtime_config::StepBudget;
use trogonai_harness_config::DEFAULT_HEADLESS_STEPS;
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};

/// `prompt` followed by the guidance the default policy attaches to every user turn.
pub fn guided(prompt: &str) -> String {
    format!(
        "{prompt}\n\n{}",
        note(builtin_prompt::policy().shared().turn_guidance().to_owned())
    )
}

/// `prompt` as the first step of an `ask` turn under the default step limit sends it:
/// [`guided`], then the note telling the model how many steps it has. That
/// note stays in the turn's history, so a later request repeats it.
pub fn guided_first_step(prompt: &str) -> String {
    let steps = StepBudget::of(DEFAULT_HEADLESS_STEPS)
        .step_guidance(&mut None, 0)
        .expect("a step limit is told on a turn's first step");
    format!("{}\n\n{}", guided(prompt), note(steps))
}

fn note(text: String) -> String {
    ContextNote {
        kind: ContextNoteKind::RuntimeGuidance,
        sources: Vec::new(),
        text,
    }
    .render()
}
