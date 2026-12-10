//! A user prompt as a provider receives it.

use trogonai_harness_agent::builtin_prompt;
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};

/// `prompt` followed by the guidance the default policy attaches to every user turn.
pub fn guided(prompt: &str) -> String {
    let note = ContextNote {
        kind: ContextNoteKind::RuntimeGuidance,
        sources: Vec::new(),
        text: builtin_prompt::policy().shared().turn_guidance().to_owned(),
    };
    format!("{prompt}\n\n{}", note.render())
}
