//! The boundary one terminal byte crosses on its way in.
//!
//! The drawing side decodes a byte, attaches whatever each surface would make
//! of it, and hands over one [`TerminalInputIngress`]. This side then routes
//! the byte through the surfaces in priority order and uses the first
//! attachment that fits. A byte produces at most one event: when a decoded
//! action has to be followed by the byte itself, the byte waits in
//! [`TerminalInputIngress::replay_byte_after_routing`] until the action has
//! been routed, so that the admission and cancellation state it is read
//! against is the state at the original boundary rather than after it moved.

use trogonai_harness_input::{Action, ShortcutAction};
use trogonai_harness_permissions::{Action as ApprovalAction, DraftEdit};

use crate::question_prompt::Action as QuestionAction;

/// A byte the drawing side could not turn into anything, with what each
/// surface would do with it if the byte reaches them.
///
/// The composer's reading is a fallback: it applies only once the surfaces
/// above it have declined the byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RawTerminalInput {
    /// The byte itself.
    pub byte: u8,
    /// What the composer would do with it, if it gets that far.
    pub composer_shortcut: Option<ShortcutAction>,
    /// What an approval prompt would do with it.
    pub approval_action: Option<ApprovalAction>,
    /// What a question prompt would do with it.
    pub question_action: Option<QuestionAction>,
}

impl RawTerminalInput {
    /// The byte with nothing attached to it yet.
    #[must_use]
    pub const fn new(byte: u8) -> Self {
        Self {
            byte,
            composer_shortcut: None,
            approval_action: None,
            question_action: None,
        }
    }
}

/// A decoded sequence, with what each surface would do with it and the state
/// captured when its leading escape byte arrived.
///
/// The captured state is why this is not just an [`Action`]. A sequence spans
/// several reads, and an escape that was going to cancel something must still
/// cancel it even if the thing it would have cancelled finished while the rest
/// of the sequence was arriving.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DecodedTerminalAction {
    /// What the sequence turned out to mean.
    pub action: Action,
    /// What the composer would do with it, if it gets that far.
    pub composer_shortcut: Option<ShortcutAction>,
    /// The edit an approval prompt would make to the note being typed on it.
    pub approval_focused_edit: Option<DraftEdit>,
    /// What a question prompt would do with it.
    pub question_action: Option<QuestionAction>,
    /// Whether an escape was already waiting to cancel something when the
    /// leading byte of this sequence arrived.
    pub cancel_pending: bool,
}

impl DecodedTerminalAction {
    /// The action with nothing attached to it yet, and nothing pending.
    #[must_use]
    pub const fn new(action: Action) -> Self {
        Self {
            action,
            composer_shortcut: None,
            approval_focused_edit: None,
            question_action: None,
            cancel_pending: false,
        }
    }
}

/// The one thing a terminal byte turned into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalInputEvent {
    /// A byte arriving inside a bracketed paste, which nothing decodes.
    PasteByte(u8),
    /// A byte that decoded to nothing on its own.
    Raw(RawTerminalInput),
    /// A whole sequence, and what it meant.
    Action(DecodedTerminalAction),
}

/// Everything one terminal byte left for this side to do.
///
/// Empty is the common case: most bytes of a decoding escape sequence leave
/// nothing behind, which is why the default value is the empty one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TerminalInputIngress {
    event: Option<TerminalInputEvent>,
    interrupts_pending_text: bool,
    replay_byte_after_routing: Option<u8>,
}

impl TerminalInputIngress {
    /// Records the event the byte produced.
    ///
    /// One byte produces at most one event, so calling this twice for the same
    /// byte is a mistake on the decoding side rather than something a caller
    /// can be told about.
    pub fn set_event(&mut self, event: TerminalInputEvent) {
        debug_assert!(self.event.is_none(), "one terminal byte produces at most one event");
        self.event = Some(event);
    }

    /// What the byte produced, if anything.
    #[must_use]
    pub const fn event(&self) -> Option<TerminalInputEvent> {
        self.event
    }

    /// Says the byte cuts off text that has not been sent yet.
    pub const fn interrupt_pending_text(&mut self) {
        self.interrupts_pending_text = true;
    }

    /// Whether the byte cuts off text that has not been sent yet.
    #[must_use]
    pub const fn interrupts_pending_text(&self) -> bool {
        self.interrupts_pending_text
    }

    /// Holds the byte back until the event above has been routed.
    pub const fn replay_after_routing(&mut self, byte: u8) {
        self.replay_byte_after_routing = Some(byte);
    }

    /// The byte waiting to be routed again once the event above is done with.
    #[must_use]
    pub const fn replay_byte_after_routing(&self) -> Option<u8> {
        self.replay_byte_after_routing
    }
}
