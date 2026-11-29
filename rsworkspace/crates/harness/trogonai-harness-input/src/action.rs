//! What a keystroke was asking for, once somebody has decoded it.
//!
//! Only the vocabulary is here. The envelopes the drawing side hands over each
//! carry an approval action, a question action and a subagent action beside the
//! composer one, and the surfaces that own those sit above this crate, so the
//! envelopes are in `trogonai_harness_agent::terminal_input`.

use trogonai_harness_types::UnixMillis;

/// Which way a mouse wheel turned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseWheel {
    /// Away from the person, toward what was written earlier.
    Up,
    /// Toward the person, back toward what was written last.
    Down,
}

/// What a mouse button did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MousePointerKind {
    /// A button went down.
    Press,
    /// The pointer moved with a button still down.
    Drag,
    /// The button came back up.
    Release,
}

/// The modifier keys held while something else happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    /// Whether shift was held.
    pub shift: bool,
    /// Whether alt was held.
    pub alt: bool,
    /// Whether control was held.
    pub ctrl: bool,
}

/// Where the mouse was, and what it did there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MousePointer {
    /// What the button did.
    pub kind: MousePointerKind,
    /// The terminal column it happened in, counted from the left.
    pub column: u16,
    /// The terminal row it happened in, counted from the top.
    pub row: u16,
    /// The modifier keys held at the time.
    pub modifiers: Modifiers,
}

/// Where a motion key means to put the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MoveKind {
    /// One character back.
    CharacterLeft,
    /// One character on.
    CharacterRight,
    /// To the start of the word before the cursor.
    WordLeft,
    /// To the end of the word after the cursor.
    WordRight,
    /// To the start of the line the cursor is on.
    LineStart,
    /// To the end of the line the cursor is on.
    LineEnd,
    /// To the very start of the message being written.
    DraftStart,
    /// To the very end of the message being written.
    DraftEnd,
    /// To the start of the paragraph before the cursor.
    ParagraphUp,
    /// To the start of the paragraph after the cursor.
    ParagraphDown,
    /// One drawn line up, which depends on how the text was wrapped.
    VisualUp,
    /// One drawn line down, which depends on how the text was wrapped.
    VisualDown,
    /// A screen's worth up, which depends on how tall the screen is.
    PageUp,
    /// A screen's worth down, which depends on how tall the screen is.
    PageDown,
}

/// One motion, and whether it drags a selection along with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MoveIntent {
    kind: MoveKind,
    extend_selection: bool,
}

impl MoveIntent {
    /// The motion on its own, leaving any selection behind.
    #[must_use]
    pub const fn new(kind: MoveKind) -> Self {
        Self {
            kind,
            extend_selection: false,
        }
    }

    /// The motion with shift held, so what it passes over becomes selected.
    #[must_use]
    pub const fn extending(kind: MoveKind) -> Self {
        Self {
            kind,
            extend_selection: true,
        }
    }

    /// Where the cursor is meant to end up.
    #[must_use]
    pub const fn kind(self) -> MoveKind {
        self.kind
    }

    /// Whether the selection grows to wherever the cursor lands.
    #[must_use]
    pub const fn extends_selection(self) -> bool {
        self.extend_selection
    }
}

/// An edit somebody asked for with a key combination.
///
/// Layout-independent: whichever keys a terminal reports for these, and
/// whichever keys a person has remapped, the answer that arrives here is what
/// they wanted done rather than what they pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutAction {
    /// Put the cursor somewhere else.
    Move(MoveIntent),
    /// Select the whole message.
    SelectAll,
    /// Copy what is selected.
    CopySelection,
    /// Cut what is selected.
    CutSelection,
    /// Walk one edit back.
    Undo,
    /// Walk one walked-back edit forward again.
    Redo,
    /// Step forward toward the message being written.
    HistoryNext,
    /// Take out the character before the cursor.
    DeleteBackward,
    /// Take out the character after the cursor.
    DeleteForward,
    /// Take out the word before the cursor.
    DeleteWordLeft,
    /// Take out back to the last stretch of whitespace.
    DeleteWhitespaceWordLeft,
    /// Take out the word after the cursor.
    DeleteWordRight,
    /// Take out back to the start of the line.
    DeleteToLineStart,
    /// Take out on to the end of the line.
    DeleteToLineEnd,
    /// Put back what was cut last.
    Yank,
    /// Draw the screen again.
    Redraw,
    /// Start another line rather than sending.
    InsertNewline,
}

/// What one decoded terminal sequence turned out to mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Step back toward the prompts already sent.
    HistoryUp,
    /// Step forward toward the message being written.
    HistoryDown,
    /// The up arrow, which the surface with focus decides the meaning of.
    CursorUp,
    /// The down arrow, which the surface with focus decides the meaning of.
    CursorDown,
    /// The left arrow.
    CursorLeft,
    /// The right arrow.
    CursorRight,
    /// A word back.
    WordLeft,
    /// A word on.
    WordRight,
    /// The home key.
    Home,
    /// The end key.
    End,
    /// A screen's worth up.
    PageUp,
    /// A screen's worth down.
    PageDown,
    /// The wheel turned.
    MouseWheel(MouseWheel),
    /// A mouse button did something somewhere.
    MousePointer(MousePointer),
    /// Take out the character after the cursor.
    DeleteNext,
    /// Take out the word before the cursor.
    DeleteWordLeft,
    /// Take out the word after the cursor.
    DeleteWordRight,
    /// Take out back to the start of the line.
    DeleteToLineStart,
    /// Take out on to the end of the line.
    DeleteToLineEnd,
    /// Take out the whole line.
    ClearLine,
    /// Show the whole conversation, or stop showing it.
    ToggleFullTranscript,
    /// Move on to the next permission mode.
    TogglePermissionMode,
    /// Open the list of every session.
    OpenAllSessions,
    /// Open the model catalog picker.
    OpenModelCatalog,
    /// Start another line rather than sending.
    InsertNewline,
    /// A bracketed paste is beginning.
    PasteStart,
    /// A bracketed paste has ended.
    PasteEnd,
    /// An edit the composer knows how to do.
    ComposerShortcut(ShortcutAction),
    /// A byte the sequence stood for, to be handled as though it were typed.
    RemappedByte(u8),
    /// The escape key on its own.
    Escape,
    /// A sequence that means nothing here.
    Ignore,
}

/// What was already true when the drawing side started decoding a sequence.
///
/// Sampled before the decoder advances rather than after, because a sequence
/// spans several reads and the answers can change while one is arriving. An
/// escape that was going to cancel something must still cancel it, even if the
/// thing it would have cancelled finished in the meantime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TerminalDecodeContext {
    /// When the first byte of the sequence arrived.
    pub now: UnixMillis,
    /// Whether a bracketed paste is being captured.
    pub paste_active: bool,
    /// Whether an escape is already waiting to cancel something.
    pub cancel_pending: bool,
    /// Whether the question prompt's own text field has the keystroke.
    pub question_freeform_selected: bool,
}

#[cfg(test)]
mod tests;
