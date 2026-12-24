//! Putting the input back to nothing, for one message or for a whole session.
//!
//! What survives a clear is what was not about to stop existing: the prompts
//! already sent, what was cut and not yet put back, and the paste being read in
//! from the terminal right now. A session reset is the same clear with those
//! let go of too, because a new session shares none of them.

use trogonai_harness_host::{Tracer, trace_log};

use crate::constants::TRACE_SCOPE;
use crate::editor::Editor;
use crate::framing::{BracketedPaste, ResetReason};
use crate::gesture::Gestures;
use crate::kill_ring::KillRing;
use crate::prompt_history::PromptHistory;
use crate::scalar::ScalarStream;
pub use crate::selection_discard::discard_selection;

/// Everything a reset reaches, borrowed for as long as the reset takes.
pub struct Resetting<'input> {
    /// The composer and everything written against its text.
    pub editor: &'input mut Editor,
    /// The prompts already sent, which a clear leaves standing.
    pub prompts: &'input mut PromptHistory,
    /// What was cut out and not yet put back.
    pub kill_ring: &'input mut KillRing,
    /// The bracketed paste being read in from the terminal.
    pub paste: &'input mut BracketedPaste,
    /// The character being assembled from partial reads.
    pub scalar: &'input mut ScalarStream,
    /// The gestures waiting on a second press to confirm them.
    pub gestures: &'input mut Gestures,
}

impl Resetting<'_> {
    /// Empties what is being typed, and forgets everything written against it.
    ///
    /// The prompts already sent stay, and so does the kill ring: a person who
    /// clears the composer to start over still expects the up arrow and a yank
    /// to give them back what they had.
    pub fn clear_current(&mut self, tracer: &Tracer) {
        self.editor.vertical.reset();
        discard_pending_scalar(tracer, self.scalar, "input_cleared");
        discard_selection(tracer, &mut self.editor.composer, "input_cleared");
        self.editor.rejection.clear();
        self.editor.composer.clear();
        self.editor.entities.clear_image_and_skill_tokens();
        self.editor.pickers.reset_inline_picker_episode();
        self.editor.pickers.reset_file_picker();
        self.editor.pickers.clear_model_picker_flow();
        self.editor.pickers.clear_provider_picker_flow();
        self.prompts.reset_navigation();
        self.editor.history.clear();
    }

    /// Empties the input the way a new session finds it.
    ///
    /// Everything a clear leaves standing goes too, and the paste goes first:
    /// bytes still arriving from the terminal belong to the session that is
    /// ending, and delivering them into the one starting would be worse than
    /// losing them.
    pub fn reset_for_session(&mut self, tracer: &Tracer) {
        self.paste.reset_with_trace(tracer, ResetReason::SessionReset);
        self.clear_current(tracer);
        self.editor.entities.reset_for_session(tracer);
        self.kill_ring.reset_for_session(tracer);

        let cleared = self.gestures.reset();
        if cleared.ctrl_c_exit() {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=ctrl_c_exit_disarmed reason=pending_gesture_reset"
            );
        }
        if cleared.escape_clear() {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=esc_clear_disarmed reason=pending_gesture_reset"
            );
        }
        if cleared.escape_interrupt() {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=esc_interrupt_disarmed reason=pending_gesture_reset"
            );
        }
    }
}

/// Throws away a character that was only partly read, saying whose it was.
///
/// The bytes already read are not a character yet and never will be, so the
/// only thing left to do with them is say what was lost and where.
pub fn discard_pending_scalar(tracer: &Tracer, scalar: &mut ScalarStream, reason: &str) {
    if let Some(dropped) = scalar.reset() {
        let owner = dropped.owner().label();
        let bytes = dropped.bytes();
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "text scalar dropped owner={owner} bytes={bytes} reason={reason}"
        );
    }
}

#[cfg(test)]
mod tests;
