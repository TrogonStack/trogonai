//! An approval prompt as somebody answers it with the keyboard.
//!
//! The prompt owns no request. What it is being asked about, the diff it is shown
//! beside and the rule a remembered answer becomes all live one layer up, which
//! is what lets the same state answer an approval on a terminal, over ACP, or in
//! a test.

use trogonai_harness_host::Tracer;
use trogonai_harness_text::{CursorMove, Deletion};
use trogonai_harness_types::MenuStep;

use crate::amendment::{AmendedChoice, Amendment};
use crate::prompt::{PromptAnswer, PromptResponse};
use trogonai_harness_text::InsertOutcome;

/// Which answers a prompt puts in front of somebody.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OfferedAnswers {
    /// Allow once, remember the answer, refuse.
    #[default]
    Every,
    /// Allow once and refuse, for a request whose answer cannot be remembered.
    WithoutRemembering,
}

impl OfferedAnswers {
    /// How many buttons the prompt has.
    #[must_use]
    pub const fn count(self) -> u8 {
        match self {
            Self::Every => 3,
            Self::WithoutRemembering => 2,
        }
    }

    /// The answer the nth button stands for.
    #[must_use]
    pub const fn answer_at(self, button: u8) -> PromptAnswer {
        match self {
            Self::Every => PromptAnswer::from_index(button),
            Self::WithoutRemembering => {
                if button == 0 {
                    PromptAnswer::Once
                } else {
                    PromptAnswer::Deny
                }
            }
        }
    }
}

/// Whether the request being answered takes a note.
///
/// The three states are named here because a prompt with no request behaves differently from
/// one that refuses notes: the second still moves the highlight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AmendmentPolicy {
    /// Nothing is being asked about.
    NoRequest,
    /// A request is up, and it takes no note.
    Refused,
    /// A request is up and takes a note.
    Allowed,
}

/// What a keystroke does to the note being typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DraftEdit {
    /// Moves the cursor.
    Move(CursorMove),
    /// Removes text around it.
    Delete(Deletion),
}

/// A keystroke, as the prompt understands it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// The interrupt: refuse, whatever is highlighted.
    Deny,
    /// Answer with what is highlighted.
    Submit,
    /// Start typing a note, or move to the next answer if this one takes none.
    Tab,
    /// Remove the character before the cursor of the note being typed.
    Backspace,
    /// The nth button, pressed by its number.
    Number(u8),
    /// A printable ASCII byte typed into the note.
    InsertAscii(u8),
    /// Move the highlight.
    MoveChoice(MenuStep),
    /// Edit the note being typed.
    EditDraft(DraftEdit),
}

/// What the prompt did with a keystroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Event {
    /// Nothing, and nothing needs redrawing.
    Nothing,
    /// Something changed on screen.
    Redraw,
    /// The prompt has been answered.
    Answered(PromptAnswer),
    /// The note is as long as it may get, and the keystroke was refused.
    LimitExceeded,
}

/// The highlighted answer, the answers on offer, and the note being typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApprovalDecision {
    button: u8,
    offered: OfferedAnswers,
    amendment: Amendment,
}

impl ApprovalDecision {
    /// A prompt with the first answer highlighted and nothing typed.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Which button is highlighted.
    #[must_use]
    pub const fn button(&self) -> u8 {
        self.button
    }

    /// Which answers are on offer.
    #[must_use]
    pub const fn offered(&self) -> OfferedAnswers {
        self.offered
    }

    /// Changes which answers are on offer.
    ///
    /// A prompt that stops offering a remembered answer also loses its third
    /// button, so a highlight that was on it comes back to the first rather than
    /// standing on a button that is no longer drawn.
    pub fn set_offered(&mut self, offered: OfferedAnswers) {
        self.offered = offered;
        if self.button >= offered.count() {
            self.button = 0;
        }
    }

    /// What answering right now would say.
    #[must_use]
    pub const fn selected_answer(&self) -> PromptAnswer {
        self.offered.answer_at(self.button)
    }

    /// Whether a note is being typed.
    #[must_use]
    pub const fn is_amending(&self) -> bool {
        self.amendment.is_active()
    }

    /// The notes attached to this prompt.
    #[must_use]
    pub const fn amendment(&self) -> &Amendment {
        &self.amendment
    }

    /// Whether the highlighted answer takes a note.
    #[must_use]
    pub fn can_amend(&self, policy: AmendmentPolicy) -> bool {
        policy == AmendmentPolicy::Allowed && AmendedChoice::for_button(self.button).is_some()
    }

    /// The note attached to the highlighted answer.
    #[must_use]
    pub fn selected_note(&self) -> &str {
        AmendedChoice::for_button(self.button).map_or("", |choice| self.amendment.draft(choice).text())
    }

    /// The answer to hand back, with the note that was typed for it.
    ///
    /// The answer is passed in rather than read off the highlight, because the
    /// interrupt refuses a call without moving it.
    #[must_use]
    pub fn response(&self, answer: PromptAnswer) -> PromptResponse {
        PromptResponse::new(answer, Some(self.selected_note().to_owned()))
    }

    /// Puts the prompt back as it was, discarding both notes.
    pub fn reset(&mut self, tracer: &Tracer, reason: &str) {
        self.button = 0;
        self.offered = OfferedAnswers::Every;
        self.amendment.discard(tracer, reason);
    }

    /// Puts the prompt back as it was once an answer has been sent.
    pub fn reset_after_submission(&mut self, tracer: &Tracer) {
        let selected = AmendedChoice::for_button(self.button);
        self.button = 0;
        self.offered = OfferedAnswers::Every;
        self.amendment.discard_after_submission(tracer, selected);
    }

    /// Types text into the note being typed, unless it would grow past `ceiling`.
    ///
    /// The paste path. A keystroke arrives as [`Action::InsertAscii`]; this is
    /// how text that was never typed one byte at a time gets in.
    pub fn insert_note(&mut self, text: &str, ceiling: usize) -> InsertOutcome {
        self.amendment.insert_within(text, ceiling)
    }

    /// Applies a keystroke.
    ///
    /// `note_limit` is how long the note may get, if the surface bounds it.
    pub fn apply(
        &mut self,
        tracer: &Tracer,
        action: Action,
        policy: AmendmentPolicy,
        note_limit: Option<usize>,
    ) -> Event {
        match action {
            Action::Deny => {
                self.amendment.discard(tracer, "ctrl_c");
                Event::Answered(PromptAnswer::Deny)
            }
            Action::Submit => Event::Answered(self.selected_answer()),
            Action::Tab => {
                if self.is_amending() {
                    return Event::Redraw;
                }
                if policy == AmendmentPolicy::NoRequest {
                    return Event::Nothing;
                }
                if self.can_amend(policy) {
                    if let Some(choice) = AmendedChoice::for_button(self.button) {
                        self.amendment.begin(choice);
                    }
                } else {
                    self.move_button(MenuStep::Next);
                }
                Event::Redraw
            }
            Action::Backspace => self.edit(DraftEdit::Delete(Deletion::Backward)),
            Action::Number(button) => {
                if button >= self.offered.count() {
                    return Event::Nothing;
                }
                if self.is_amending() {
                    return self.insert_ascii(b'1' + button, note_limit);
                }
                self.button = button;
                Event::Answered(self.selected_answer())
            }
            Action::InsertAscii(byte) => self.insert_ascii(byte, note_limit),
            Action::MoveChoice(step) => {
                self.move_button(step);
                Event::Redraw
            }
            Action::EditDraft(edit) => self.edit(edit),
        }
    }

    fn edit(&mut self, edit: DraftEdit) -> Event {
        if !self.is_amending() {
            return Event::Nothing;
        }
        match edit {
            DraftEdit::Move(motion) => self.amendment.move_cursor(motion),
            DraftEdit::Delete(deletion) => self.amendment.delete(deletion),
        };
        Event::Redraw
    }

    fn insert_ascii(&mut self, byte: u8, note_limit: Option<usize>) -> Event {
        if !self.is_amending() || !(byte == b' ' || byte.is_ascii_graphic()) {
            return Event::Nothing;
        }
        let mut encoded = [0u8; 1];
        let text = char::from(byte).encode_utf8(&mut encoded);
        let Some(ceiling) = note_limit else {
            self.amendment.insert(text);
            return Event::Redraw;
        };
        match self.amendment.insert_within(text, ceiling) {
            InsertOutcome::Inserted => Event::Redraw,
            InsertOutcome::Inactive => Event::Nothing,
            InsertOutcome::LimitExceeded => Event::LimitExceeded,
        }
    }

    fn move_button(&mut self, step: MenuStep) {
        let count = usize::from(self.offered.count());
        if let Some(next) = step.wrapping_from(usize::from(self.button), count) {
            self.button = u8::try_from(next).unwrap_or(self.button);
        }
        self.amendment.clear_active();
    }
}

#[cfg(test)]
mod tests;
