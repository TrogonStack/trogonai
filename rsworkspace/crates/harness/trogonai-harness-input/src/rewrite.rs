//! Putting a whole different message in the composer.
//!
//! Nothing written against the old text can survive that. Every placeholder
//! goes, because the text they stood inside is gone and nothing renumbers them
//! into the new one. Every step of undo goes with them, because the first step
//! back would put the old text in without the things its placeholders stood
//! for. What is dropped is counted and said out loud, since a person who loses
//! an attached image to a completion they picked deserves to be able to find
//! out why.

use trogonai_harness_host::{Tracer, trace_log};

use crate::constants::TRACE_SCOPE;
use crate::editor::Editor;
use crate::entities::RegisteredEntities;
use crate::selection_discard::discard_selection;

/// How much a rewrite is about to throw away.
///
/// Counted before anything is touched, so that the line said out loud is about
/// what the composer was holding rather than about whatever is left by the
/// time the clearing is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Dropped {
    /// How many pasted blocks the text stood for.
    pastes: usize,
    /// How many image placeholders it had in it.
    images: usize,
    /// How many skill tokens were bound in it.
    skills: usize,
}

impl Dropped {
    /// What `entities` is holding right now.
    fn taken_from(entities: &RegisteredEntities) -> Self {
        Self {
            pastes: entities.pastes().len(),
            images: entities.images().len(),
            skills: entities.skills().len(),
        }
    }

    /// Says what is going, one line per kind that has anything in it.
    fn trace(self, tracer: &Tracer) {
        if self.pastes > 0 {
            let count = self.pastes;
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "pasted blocks dropped count={count} reason=input_replaced"
            );
        }
        if self.images > 0 {
            let count = self.images;
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "image tokens dropped count={count} reason=input_replaced"
            );
        }
        if self.skills > 0 {
            let count = self.skills;
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "skill tokens dropped count={count} reason=input_replaced"
            );
        }
    }
}

impl Editor {
    /// Puts `text` in the composer in place of everything that was there.
    ///
    /// The cursor lands after what arrived, and the paste numbers already
    /// handed out stay handed out, so a placeholder a person has already seen
    /// cannot come back meaning something else.
    pub fn rewrite(&mut self, tracer: &Tracer, text: &str) {
        let dropped = Dropped::taken_from(&self.entities);

        self.vertical.reset();
        discard_selection(tracer, &mut self.composer, "input_replaced");
        self.pickers.clear_model_picker_flow();
        self.pickers.clear_provider_picker_flow();
        dropped.trace(tracer);
        self.entities.clear_pastes();
        self.entities.clear_image_and_skill_tokens();
        self.composer.set_text(text);
        self.history.clear();
        self.pickers.reset_inline_picker_episode();
        self.pickers.reset_file_picker();
        self.rejection.clear();
    }
}

#[cfg(test)]
mod tests;
