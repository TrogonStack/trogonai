//! The batch of questions somebody is answering, and where they are in it.
//!
//! Nothing here draws anything. What a front end needs is a [`Projection`],
//! which is a borrowed look at the entry being answered, and [`Event`], which
//! says what changed and whether the batch is finished.
//!
//! Text typed into the freeform slot is a [`Draft`], so the cursor cannot be
//! left indexing a buffer it does not belong to, and a draft that is thrown
//! away unsent is traced: somebody wrote it, and they are owed a record of
//! where it went.

use trogonai_harness_host::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_text::{CursorMove, Deletion, Draft, InsertOutcome};
use trogonai_harness_types::question::{QuestionAnswer, QuestionBatchEntry};

pub use crate::constants::FREEFORM_LABEL;

/// Which way through the choices the highlight moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChoiceDirection {
    /// Up the list, wrapping to the last choice from the first.
    Previous,
    /// Down the list, wrapping to the first choice from the last.
    Next,
}

/// Whether a batch offers the freeform slot at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FreeformSlot {
    /// Every question gets the slot appended to its choices.
    Offered,
    /// The questions offer only what the model offered.
    Withheld,
}

impl FreeformSlot {
    const fn count(self) -> usize {
        match self {
            Self::Offered => 1,
            Self::Withheld => 0,
        }
    }
}

/// What a keystroke does to the text in the freeform slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FreeformEdit {
    /// Puts the cursor somewhere else.
    Move(CursorMove),
    /// Takes text out around the cursor.
    Delete(Deletion),
}

/// One character somebody typed into the freeform slot.
///
/// Holding one of these is that acceptance, so the prompt has nothing left to check: a
/// keystroke that is not printable ASCII cannot be turned into an [`Action`] in the first
/// place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypedCharacter(char);

impl TypedCharacter {
    /// The character, if it is one a freeform answer may hold.
    #[must_use]
    pub const fn new(scalar: char) -> Option<Self> {
        if scalar == ' ' || scalar.is_ascii_graphic() {
            Some(Self(scalar))
        } else {
            None
        }
    }

    /// The character itself.
    #[must_use]
    pub const fn scalar(self) -> char {
        self.0
    }
}

impl core::fmt::Display for TypedCharacter {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(self.0.encode_utf8(&mut [0_u8; 4]))
    }
}

/// One thing somebody did to the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Walk away from the whole batch.
    Cancel,
    /// Answer the question being looked at with the choice highlighted.
    Submit,
    /// Look at the next question without answering this one.
    NextEntry,
    /// Highlight the choice at this position, and answer with it unless it is
    /// the freeform slot.
    SelectOrdinal(usize),
    /// Type a character into the freeform slot.
    Insert(TypedCharacter),
    /// Move the highlight.
    MoveChoice(ChoiceDirection),
    /// Edit the text in the freeform slot.
    EditFreeform(FreeformEdit),
}

/// What became of an [`Action`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Event {
    /// The action did not apply here, and nothing changed.
    Nothing,
    /// Something changed that a front end has to show.
    Redraw,
    /// The question at this position was answered, and others are still open.
    Answered(usize),
    /// Every question in the batch has an answer.
    AllDecided,
    /// The batch was walked away from.
    Cancelled,
    /// The freeform slot is as long as it may get, and nothing was typed in.
    LimitExceeded,
}

/// One thing a question can be answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    label: String,
    description: Option<String>,
    freeform: bool,
}

impl Choice {
    /// What the choice is called.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// What choosing it means, when that is not obvious from the label.
    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// Whether this is the slot that takes typed text rather than a label.
    #[must_use]
    pub const fn is_freeform(&self) -> bool {
        self.freeform
    }
}

/// What a question was answered with.
///
/// They are one thing: what was confirmed, and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    Chosen(String),
    Freeform(String),
}

impl Answer {
    fn text(&self) -> &str {
        match self {
            Self::Chosen(text) | Self::Freeform(text) => text,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Entry {
    question: String,
    choices: Vec<Choice>,
    choice_index: usize,
    answer: Option<Answer>,
    draft: Draft,
    preferred_column: Option<usize>,
}

impl Entry {
    fn selected(&self) -> Option<&Choice> {
        if self.choices.is_empty() {
            return None;
        }
        self.choices.get(self.choice_index.min(self.choices.len() - 1))
    }
}

/// A borrowed look at the question being answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryProjection<'a> {
    /// What is being asked.
    pub question: &'a str,
    /// Everything it can be answered with, the freeform slot last.
    pub choices: &'a [Choice],
    /// Which of them is highlighted.
    pub choice_index: usize,
    /// What has been typed into the freeform slot.
    pub draft: &'a str,
    /// Where the cursor sits in that text, as a byte offset.
    pub cursor: usize,
}

/// A borrowed look at the whole prompt.
///
/// Every slice in it stays good only until the prompt is touched again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Projection<'a> {
    /// The question being answered, unless every one of them has an answer.
    pub current: Option<EntryProjection<'a>>,
    /// Which question that is.
    pub index: usize,
    /// How many questions the batch holds.
    pub count: usize,
}

impl Projection<'_> {
    /// Whether the highlighted choice is the freeform slot.
    #[must_use]
    pub fn is_freeform_selected(&self) -> bool {
        let Some(entry) = self.current else {
            return false;
        };
        if entry.choices.is_empty() {
            return false;
        }
        entry.choices[entry.choice_index.min(entry.choices.len() - 1)].freeform
    }
}

/// Where the cursor is in the freeform slot, and what column it is aiming for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreeformCursorView<'a> {
    /// What has been typed.
    pub text: &'a str,
    /// Where the cursor sits, as a byte offset.
    pub cursor: usize,
    /// The column a run of up-and-down moves is trying to hold, if one is
    /// under way.
    pub preferred_column: Option<usize>,
    /// Which choice is highlighted.
    pub choice_index: usize,
}

/// A batch of questions being answered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuestionPrompt {
    active: bool,
    entries: Vec<Entry>,
    current_index: usize,
}

impl QuestionPrompt {
    /// No batch, and nothing being answered.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a batch is being answered.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// A borrowed look at the prompt, if one is up.
    #[must_use]
    pub fn projection(&self) -> Option<Projection<'_>> {
        if !self.active {
            return None;
        }
        Some(Projection {
            current: self.entries.get(self.current_index).map(|entry| EntryProjection {
                question: &entry.question,
                choices: &entry.choices,
                choice_index: entry.choice_index,
                draft: entry.draft.text(),
                cursor: entry.draft.cursor(),
            }),
            index: self.current_index,
            count: self.entries.len(),
        })
    }

    /// Rebuilds the prompt from a batch, and does nothing when the batch it is
    /// already showing is the same one.
    pub fn sync(&mut self, tracer: &Tracer, entries: &[QuestionBatchEntry], slot: FreeformSlot) {
        if self.active && self.matches(entries, slot) {
            return;
        }
        self.discard(tracer, "prompt_replaced");
        self.entries = entries
            .iter()
            .map(|incoming| Entry {
                question: incoming.question.clone(),
                choices: incoming
                    .options
                    .iter()
                    .map(|option| Choice {
                        label: option.label.clone(),
                        description: option.description.clone(),
                        freeform: false,
                    })
                    .chain(match slot {
                        FreeformSlot::Offered => Some(Choice {
                            label: FREEFORM_LABEL.to_owned(),
                            description: None,
                            freeform: true,
                        }),
                        FreeformSlot::Withheld => None,
                    })
                    .collect(),
                ..Entry::default()
            })
            .collect();
        self.active = true;
    }

    fn matches(&self, entries: &[QuestionBatchEntry], slot: FreeformSlot) -> bool {
        if self.entries.len() != entries.len() {
            return false;
        }
        self.entries.iter().zip(entries).all(|(owned, incoming)| {
            owned.question == incoming.question
                && owned.choices.len() == incoming.options.len() + slot.count()
                && owned.choices.iter().zip(&incoming.options).all(|(held, offered)| {
                    held.label == offered.label
                        && held.description.as_deref().unwrap_or("") == offered.description.as_deref().unwrap_or("")
                })
                && (slot == FreeformSlot::Withheld || owned.choices.last().is_some_and(Choice::is_freeform))
        })
    }

    /// Throws the batch away.
    pub fn discard(&mut self, tracer: &Tracer, reason: &str) {
        self.active = false;
        self.current_index = 0;
        for (index, entry) in self.entries.iter().enumerate() {
            trace_discarded_draft(tracer, entry, index, reason);
        }
        self.entries.clear();
    }

    /// Throws the batch away once its answers have been sent.
    ///
    /// A draft that was typed into a slot nobody chose is traced, and so is one
    /// that was edited after the answer went: both are text somebody wrote that
    /// nothing was done with.
    pub fn reset_after_submission(&mut self, tracer: &Tracer) {
        self.active = false;
        self.current_index = 0;
        for (index, entry) in self.entries.iter().enumerate() {
            match &entry.answer {
                Some(Answer::Freeform(confirmed)) => {
                    if entry.draft.text() != confirmed {
                        trace_discarded_bytes(tracer, index, "accepted_submission_changed", entry.draft.len());
                    }
                }
                _ => trace_discarded_draft(tracer, entry, index, "accepted_submission_unselected"),
            }
        }
        self.entries.clear();
    }

    /// The label highlighted in the question being answered.
    #[must_use]
    pub fn selected_label(&self) -> Option<&str> {
        if !self.active {
            return None;
        }
        self.entries
            .get(self.current_index)
            .and_then(Entry::selected)
            .map(Choice::label)
    }

    /// What every question was answered with, once every one of them has been.
    #[must_use]
    pub fn answers(&self) -> Option<Vec<&str>> {
        self.entries
            .iter()
            .map(|entry| entry.answer.as_ref().map(Answer::text))
            .collect()
    }

    /// Every question paired with what it was answered with.
    #[must_use]
    pub fn question_answers(&self) -> Vec<QuestionAnswer> {
        self.entries
            .iter()
            .map(|entry| QuestionAnswer::new(entry.question.clone(), entry.answer.as_ref().map_or("", Answer::text)))
            .collect()
    }

    /// Applies an action, with nothing to say how long a freeform answer may
    /// get.
    pub fn apply(&mut self, action: Action) -> Event {
        self.apply_with_limit(action, None)
    }

    /// Applies an action, refusing typed text that would push the freeform
    /// answer past `ceiling` bytes.
    pub fn apply_within(&mut self, action: Action, ceiling: usize) -> Event {
        self.apply_with_limit(action, Some(ceiling))
    }

    fn apply_with_limit(&mut self, action: Action, ceiling: Option<usize>) -> Event {
        match action {
            Action::Cancel => Event::Cancelled,
            Action::Submit => self.advance_on_decision(),
            Action::NextEntry => {
                self.cycle_page();
                Event::Redraw
            }
            Action::SelectOrdinal(index) => self.select_ordinal(index),
            Action::Insert(typed) => self.insert_typed(typed, ceiling),
            Action::MoveChoice(direction) => {
                if self.has_current_choices() {
                    self.move_choice(direction);
                    Event::Redraw
                } else {
                    Event::Nothing
                }
            }
            Action::EditFreeform(edit) => {
                if self.apply_freeform_edit(edit) {
                    Event::Redraw
                } else {
                    Event::Nothing
                }
            }
        }
    }

    fn has_current_choices(&self) -> bool {
        self.active
            && self
                .entries
                .get(self.current_index)
                .is_some_and(|entry| !entry.choices.is_empty())
    }

    fn select_ordinal(&mut self, index: usize) -> Event {
        if !self.active || self.current_index >= self.entries.len() {
            return Event::Nothing;
        }
        let entry = &mut self.entries[self.current_index];
        let Some(choice) = entry.choices.get(index) else {
            return Event::Nothing;
        };
        let freeform = choice.freeform;
        entry.preferred_column = None;
        entry.choice_index = index;
        if freeform {
            return Event::Redraw;
        }
        self.advance_on_decision()
    }

    fn insert_typed(&mut self, typed: TypedCharacter, ceiling: Option<usize>) -> Event {
        if !self.is_freeform_selected() {
            return Event::Nothing;
        }
        let mut encoded = [0_u8; 4];
        let text = typed.scalar().encode_utf8(&mut encoded);
        let Some(limit) = ceiling else {
            let entry = &mut self.entries[self.current_index];
            entry.draft.insert(text);
            entry.preferred_column = None;
            return Event::Redraw;
        };
        match self.insert_freeform(text, limit) {
            InsertOutcome::Inserted => Event::Redraw,
            InsertOutcome::Inactive => Event::Nothing,
            InsertOutcome::LimitExceeded => Event::LimitExceeded,
        }
    }

    fn apply_freeform_edit(&mut self, edit: FreeformEdit) -> bool {
        if !self.is_freeform_selected() {
            return false;
        }
        let entry = &mut self.entries[self.current_index];
        entry.preferred_column = None;
        match edit {
            FreeformEdit::Move(motion) => entry.draft.move_cursor(motion),
            FreeformEdit::Delete(deletion) => entry.draft.delete(deletion),
        };
        true
    }

    /// Whether the highlighted choice is the freeform slot.
    #[must_use]
    pub fn is_freeform_selected(&self) -> bool {
        self.active
            && self
                .entries
                .get(self.current_index)
                .and_then(Entry::selected)
                .is_some_and(Choice::is_freeform)
    }

    /// How much has been typed into the freeform slot.
    #[must_use]
    pub fn freeform_draft_len(&self) -> usize {
        if self.is_freeform_selected() {
            self.entries[self.current_index].draft.len()
        } else {
            0
        }
    }

    /// Empties the freeform slot without leaving it, so somebody who cleared it
    /// by accident can carry on typing.
    pub fn clear_freeform_draft(&mut self, tracer: &Tracer, reason: &str) {
        if !self.is_freeform_selected() {
            return;
        }
        let index = self.current_index;
        trace_discarded_draft(tracer, &self.entries[index], index, reason);
        let entry = &mut self.entries[index];
        entry.draft.clear();
        entry.preferred_column = None;
    }

    /// Where the cursor is in the freeform slot, if that is what is highlighted.
    #[must_use]
    pub fn freeform_cursor_view(&self) -> Option<FreeformCursorView<'_>> {
        if !self.is_freeform_selected() {
            return None;
        }
        let entry = &self.entries[self.current_index];
        Some(FreeformCursorView {
            text: entry.draft.text(),
            cursor: entry.draft.cursor(),
            preferred_column: entry.preferred_column,
            choice_index: entry.choice_index,
        })
    }

    /// Puts the cursor where a move up or down the wrapped text landed, and
    /// remembers the column that move is holding to.
    ///
    /// The offset is clamped to the text and snapped into the character it lands in.
    pub fn apply_freeform_cursor_move(&mut self, cursor: usize, preferred_column: usize) {
        if !self.is_freeform_selected() {
            return;
        }
        let entry = &mut self.entries[self.current_index];
        entry.draft.set_cursor(cursor);
        entry.preferred_column = Some(preferred_column);
    }

    /// Types a whole pasted payload into the freeform slot at the cursor.
    pub fn insert_freeform(&mut self, text: &str, ceiling: usize) -> InsertOutcome {
        if !self.is_freeform_selected() {
            return InsertOutcome::Inactive;
        }
        if text.is_empty() {
            return InsertOutcome::Inserted;
        }
        let entry = &mut self.entries[self.current_index];
        if entry.draft.insert_within(text, ceiling) {
            entry.preferred_column = None;
            InsertOutcome::Inserted
        } else {
            InsertOutcome::LimitExceeded
        }
    }

    /// Moves the highlight, wrapping at both ends.
    pub fn move_choice(&mut self, direction: ChoiceDirection) {
        if !self.active || self.current_index >= self.entries.len() {
            return;
        }
        let entry = &mut self.entries[self.current_index];
        let count = entry.choices.len();
        if count == 0 {
            return;
        }
        entry.preferred_column = None;
        entry.choice_index = match direction {
            ChoiceDirection::Previous => entry.choice_index.checked_sub(1).unwrap_or(count - 1),
            ChoiceDirection::Next => {
                if entry.choice_index + 1 >= count {
                    0
                } else {
                    entry.choice_index + 1
                }
            }
        };
    }

    /// Goes back to the question before this one, leaving its answer alone so
    /// it can be answered again.
    pub fn retreat(&mut self) -> Event {
        if !self.active || self.current_index == 0 {
            return Event::Nothing;
        }
        if let Some(entry) = self.entries.get_mut(self.current_index) {
            entry.preferred_column = None;
        }
        self.current_index -= 1;
        self.entries[self.current_index].preferred_column = None;
        Event::Redraw
    }

    fn advance_on_decision(&mut self) -> Event {
        let answered = self.current_index;
        let count = self.entries.len();
        if answered >= count {
            return Event::Nothing;
        }
        let entry = &mut self.entries[answered];
        let Some(choice) = entry.selected() else {
            return Event::Nothing;
        };
        if choice.freeform && entry.choices.len() > 1 && entry.draft.text().trim_ascii().is_empty() {
            return Event::Nothing;
        }
        let confirmed = if choice.freeform {
            Answer::Freeform(entry.draft.text().to_owned())
        } else {
            Answer::Chosen(choice.label.clone())
        };
        entry.answer = Some(confirmed);
        entry.preferred_column = None;

        for offset in 1..count {
            let candidate = (answered + offset) % count;
            if self.entries[candidate].answer.is_none() {
                self.current_index = candidate;
                self.entries[candidate].preferred_column = None;
                return Event::Answered(answered);
            }
        }
        self.current_index = count;
        Event::AllDecided
    }

    fn cycle_page(&mut self) {
        if !self.active || self.entries.is_empty() {
            return;
        }
        if let Some(entry) = self.entries.get_mut(self.current_index) {
            entry.preferred_column = None;
        }
        self.current_index = (self.current_index + 1) % self.entries.len();
        self.entries[self.current_index].preferred_column = None;
    }
}

fn trace_discarded_draft(tracer: &Tracer, entry: &Entry, index: usize, reason: &str) {
    if entry.draft.is_empty() {
        return;
    }
    trace_discarded_bytes(tracer, index, reason, entry.draft.len());
}

fn trace_discarded_bytes(tracer: &Tracer, index: usize, reason: &str, bytes: usize) {
    trace_log!(
        tracer,
        "input",
        "question draft discarded reason={reason} entry={index} bytes={bytes}"
    );
}

#[cfg(test)]
mod tests;
