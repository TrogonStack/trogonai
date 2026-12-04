//! The note somebody types onto an approval before answering it.
//!
//! Discarding a note that was typed and never sent is traced, because a person
//! who wrote a paragraph explaining a refusal and saw it vanish is owed a record
//! of where it went.

use trogonai_harness_host::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_text::{CursorMove, Deletion, Draft, InsertOutcome};

/// Which of an approval's answers a note is being typed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AmendedChoice {
    /// Allowing the call this once.
    Allow,
    /// Refusing it.
    Deny,
}

impl AmendedChoice {
    /// Both answers a note can be attached to, in the order they are offered.
    pub const ALL: [Self; 2] = [Self::Allow, Self::Deny];

    /// The answer at `index` of a prompt's buttons, if that button takes a note.
    ///
    /// Only the first and third do.
    #[must_use]
    pub const fn for_button(index: u8) -> Option<Self> {
        match index {
            0 => Some(Self::Allow),
            2 => Some(Self::Deny),
            _ => None,
        }
    }

    /// How a trace line names this answer.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Allow => "yes",
            Self::Deny => "no",
        }
    }
}

impl core::fmt::Display for AmendedChoice {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// The notes attached to an approval prompt, and which one is being typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Amendment {
    active: Option<AmendedChoice>,
    allow: Draft,
    deny: Draft,
}

impl Amendment {
    /// Two empty notes, neither of them being typed.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts typing the note for `choice`.
    pub fn begin(&mut self, choice: AmendedChoice) {
        self.active = Some(choice);
    }

    /// Whether a note is being typed.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Which note is being typed.
    #[must_use]
    pub const fn active_choice(&self) -> Option<AmendedChoice> {
        self.active
    }

    /// The note attached to `choice`, typed or not.
    #[must_use]
    pub const fn draft(&self, choice: AmendedChoice) -> &Draft {
        match choice {
            AmendedChoice::Allow => &self.allow,
            AmendedChoice::Deny => &self.deny,
        }
    }

    /// The note being typed.
    #[must_use]
    pub const fn active_draft(&self) -> Option<&Draft> {
        match self.active {
            Some(choice) => Some(self.draft(choice)),
            None => None,
        }
    }

    const fn active_draft_mut(&mut self) -> Option<&mut Draft> {
        match self.active {
            Some(AmendedChoice::Allow) => Some(&mut self.allow),
            Some(AmendedChoice::Deny) => Some(&mut self.deny),
            None => None,
        }
    }

    /// Types text into the note being typed, with no length to answer to.
    pub fn insert(&mut self, text: &str) -> InsertOutcome {
        let Some(draft) = self.active_draft_mut() else {
            return InsertOutcome::Inactive;
        };
        draft.insert(text);
        InsertOutcome::Inserted
    }

    /// Types text into the note being typed, unless it would grow past `ceiling`.
    pub fn insert_within(&mut self, text: &str, ceiling: usize) -> InsertOutcome {
        let Some(draft) = self.active_draft_mut() else {
            return InsertOutcome::Inactive;
        };
        if text.is_empty() {
            return InsertOutcome::Inserted;
        }
        if draft.insert_within(text, ceiling) {
            InsertOutcome::Inserted
        } else {
            InsertOutcome::LimitExceeded
        }
    }

    /// Moves the cursor within the note being typed.
    pub fn move_cursor(&mut self, motion: CursorMove) -> bool {
        self.active_draft_mut().is_some_and(|draft| draft.move_cursor(motion))
    }

    /// Removes text around the cursor of the note being typed.
    pub fn delete(&mut self, deletion: Deletion) -> bool {
        self.active_draft_mut().is_some_and(|draft| draft.delete(deletion))
    }

    /// Stops typing, and keeps what was typed.
    ///
    /// What the prompt does when the highlighted answer moves: the note stays
    /// attached to the answer it was written for, so coming back to that answer
    /// finds it again.
    pub fn clear_active(&mut self) {
        self.active = None;
    }

    /// Throws both notes away.
    pub fn discard(&mut self, tracer: &Tracer, reason: &str) {
        for choice in AmendedChoice::ALL {
            self.discard_draft(tracer, choice, reason);
        }
        self.active = None;
    }

    /// Throws both notes away once an answer has been sent.
    ///
    /// The note that went with the answer is gone because it was delivered.
    /// The other one is gone because the prompt is, and that one is traced:
    /// nobody sent it, and it was still text somebody wrote.
    pub fn discard_after_submission(&mut self, tracer: &Tracer, selected: Option<AmendedChoice>) {
        for choice in AmendedChoice::ALL {
            if selected == Some(choice) {
                self.draft_mut(choice).clear();
            } else {
                self.discard_draft(tracer, choice, "accepted_submission_unselected");
            }
        }
        self.active = None;
    }

    const fn draft_mut(&mut self, choice: AmendedChoice) -> &mut Draft {
        match choice {
            AmendedChoice::Allow => &mut self.allow,
            AmendedChoice::Deny => &mut self.deny,
        }
    }

    fn discard_draft(&mut self, tracer: &Tracer, choice: AmendedChoice, reason: &str) {
        let draft = self.draft_mut(choice);
        if !draft.is_empty() {
            let bytes = draft.len();
            trace_log!(
                tracer,
                "permission",
                "approval feedback discarded reason={reason} choice={choice} bytes={bytes}"
            );
        }
        self.draft_mut(choice).clear();
    }
}

#[cfg(test)]
mod tests;
