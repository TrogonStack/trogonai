//! Keys that mean something only when they are pressed twice.

use std::time::Duration;

use trogonai_harness_types::UnixMillis;

pub use crate::constants::{CTRL_C_EXIT_WINDOW, ESCAPE_CLEAR_WINDOW, ESCAPE_INTERRUPT_WINDOW};

/// What a press amounted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// The first press: a hint is showing and the caller should do nothing yet.
    Armed,
    /// The confirming press: the caller should act.
    Activated,
}

/// Which hints a reset took down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cleared {
    ctrl_c_exit: bool,
    escape_clear: bool,
    escape_interrupt: bool,
}

impl Cleared {
    /// Whether the exit hint was showing.
    #[must_use]
    pub const fn ctrl_c_exit(self) -> bool {
        self.ctrl_c_exit
    }

    /// Whether the clear hint was showing.
    #[must_use]
    pub const fn escape_clear(self) -> bool {
        self.escape_clear
    }

    /// Whether the interrupt hint was showing.
    #[must_use]
    pub const fn escape_interrupt(self) -> bool {
        self.escape_interrupt
    }

    /// Whether anything was showing, and so whether the screen has to change.
    #[must_use]
    pub const fn any(self) -> bool {
        self.ctrl_c_exit || self.escape_clear || self.escape_interrupt
    }
}

/// The moments the confirm-twice keys were last pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Gestures {
    ctrl_c_exit: Option<UnixMillis>,
    escape_clear: Option<UnixMillis>,
    escape_interrupt: Option<UnixMillis>,
}

impl Gestures {
    /// No hint showing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ctrl_c_exit: None,
            escape_clear: None,
            escape_interrupt: None,
        }
    }

    /// When the exit hint was armed, if it is showing.
    #[must_use]
    pub const fn ctrl_c_exit_armed_at(self) -> Option<UnixMillis> {
        self.ctrl_c_exit
    }

    /// When the clear hint was armed, if it is showing.
    #[must_use]
    pub const fn escape_clear_armed_at(self) -> Option<UnixMillis> {
        self.escape_clear
    }

    /// Whether the exit hint is showing.
    #[must_use]
    pub const fn is_ctrl_c_exit_armed(self) -> bool {
        self.ctrl_c_exit.is_some()
    }

    /// Whether the clear hint is showing.
    #[must_use]
    pub const fn is_escape_clear_armed(self) -> bool {
        self.escape_clear.is_some()
    }

    /// When the interrupt hint was armed, if it is showing.
    #[must_use]
    pub const fn escape_interrupt_armed_at(self) -> Option<UnixMillis> {
        self.escape_interrupt
    }

    /// Whether the interrupt hint is showing.
    #[must_use]
    pub const fn is_escape_interrupt_armed(self) -> bool {
        self.escape_interrupt.is_some()
    }

    /// Reads a Ctrl-C.
    ///
    /// An activating press leaves the hint armed, because leaving is what
    /// happens next and there is nothing left to show it to.
    pub fn press_ctrl_c_exit(&mut self, now: UnixMillis) -> Press {
        if inside(self.ctrl_c_exit, now, CTRL_C_EXIT_WINDOW, Bound::Exclusive) == Some(true) {
            return Press::Activated;
        }
        self.ctrl_c_exit = Some(now);
        Press::Armed
    }

    /// Reads an escape.
    ///
    /// An activating press disarms, because the field it cleared is still there
    /// and a hint about clearing it again would be a hint about nothing.
    pub fn press_escape_clear(&mut self, now: UnixMillis) -> Press {
        if inside(self.escape_clear, now, ESCAPE_CLEAR_WINDOW, Bound::Inclusive) == Some(true) {
            self.escape_clear = None;
            return Press::Activated;
        }
        self.escape_clear = Some(now);
        Press::Armed
    }

    /// Reads an escape meant to interrupt something in flight.
    ///
    /// An activating press disarms, like clearing, because the field is still
    /// there and a hint about interrupting again would be a hint about nothing.
    pub fn press_escape_interrupt(&mut self, now: UnixMillis) -> Press {
        if inside(self.escape_interrupt, now, ESCAPE_INTERRUPT_WINDOW, Bound::Inclusive) == Some(true) {
            self.escape_interrupt = None;
            return Press::Activated;
        }
        self.escape_interrupt = Some(now);
        Press::Armed
    }

    /// Takes the exit hint down, and says whether it was showing.
    pub fn disarm_ctrl_c_exit(&mut self) -> bool {
        self.ctrl_c_exit.take().is_some()
    }

    /// Takes the clear hint down, and says whether it was showing.
    pub fn disarm_escape_clear(&mut self) -> bool {
        self.escape_clear.take().is_some()
    }

    /// Takes the interrupt hint down, and says whether it was showing.
    pub fn disarm_escape_interrupt(&mut self) -> bool {
        self.escape_interrupt.take().is_some()
    }

    /// Takes the exit hint down if its window has passed.
    pub fn expire_ctrl_c_exit(&mut self, now: UnixMillis) -> bool {
        if inside(self.ctrl_c_exit, now, CTRL_C_EXIT_WINDOW, Bound::Exclusive) != Some(false) {
            return false;
        }
        self.disarm_ctrl_c_exit()
    }

    /// Takes the clear hint down if its window has passed.
    pub fn expire_escape_clear(&mut self, now: UnixMillis) -> bool {
        if inside(self.escape_clear, now, ESCAPE_CLEAR_WINDOW, Bound::Inclusive) != Some(false) {
            return false;
        }
        self.disarm_escape_clear()
    }

    /// Takes the interrupt hint down if its window has passed.
    pub fn expire_escape_interrupt(&mut self, now: UnixMillis) -> bool {
        if inside(self.escape_interrupt, now, ESCAPE_INTERRUPT_WINDOW, Bound::Inclusive) != Some(false) {
            return false;
        }
        self.disarm_escape_interrupt()
    }

    /// Takes every hint down whose window has passed, and says which ones
    /// were showing.
    ///
    /// A loop that has no input to react to calls this, so a footer still
    /// promising a second press stops promising it once that press can no
    /// longer deliver.
    pub fn expire(&mut self, now: UnixMillis) -> Cleared {
        Cleared {
            ctrl_c_exit: self.expire_ctrl_c_exit(now),
            escape_clear: self.expire_escape_clear(now),
            escape_interrupt: self.expire_escape_interrupt(now),
        }
    }

    /// Takes every hint down, and says which ones were showing.
    pub fn reset(&mut self) -> Cleared {
        Cleared {
            ctrl_c_exit: self.disarm_ctrl_c_exit(),
            escape_clear: self.disarm_escape_clear(),
            escape_interrupt: self.disarm_escape_interrupt(),
        }
    }
}

/// Which way the far edge of a window falls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bound {
    Exclusive,
    Inclusive,
}

/// Whether `now` is inside `window` of `armed`, when that can be told at all.
///
/// Nothing armed and a clock that stepped backwards both answer `None`, and the
/// two callers read that the same way round: a press whose distance from the
/// first one cannot be measured is a first press rather than a confirmation, and
/// a hint whose age cannot be measured stays up rather than vanishing under
/// someone mid-gesture.
fn inside(armed: Option<UnixMillis>, now: UnixMillis, window: Duration, bound: Bound) -> Option<bool> {
    let elapsed = now.since(armed?)?;
    Some(match bound {
        Bound::Exclusive => elapsed < window,
        Bound::Inclusive => elapsed <= window,
    })
}

#[cfg(test)]
mod tests;
