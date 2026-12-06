//! Choosing a team from the list `trogonai-agent login` prints.
//!
//! The drawing and the raw mode stay behind. They are the same escape codes and
//! the same `termios` fields every other screen in the runtime needs, so they belong with
//! the terminal rather than with signing in.
//!
//! This is not the picker in [`crate::picker_runtime`]. That one is the
//! full-screen credential screen, which reaches teams through a query field; the
//! reference has both, and this is the inline one `trogonai-agent login` prints after the
//! grant arrives.

use std::num::NonZeroUsize;

mod constants;
use constants::{END_OF_TEXT, END_OF_TRANSMISSION, ESCAPE};

/// What a read from the keyboard means to the team list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TeamPickerKey {
    /// Towards the top of the list.
    Up,
    /// Towards the bottom of the list.
    Down,
    /// Take the team the highlight is on.
    Enter,
    /// Leave without choosing.
    Cancel,
    /// Take the team at this position, counting the list from one.
    Number(usize),
    /// Nothing the list has an answer for.
    Ignored,
}

impl TeamPickerKey {
    /// What one read of the keyboard means.
    ///
    /// A read rather than a byte, because an arrow key arrives as three bytes
    /// and a terminal hands them over together.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        let Some(&first) = bytes.first() else {
            return Self::Ignored;
        };
        match first {
            b'\r' | b'\n' => Self::Enter,
            END_OF_TEXT | END_OF_TRANSMISSION => Self::Cancel,
            b'1'..=b'9' => Self::Number(usize::from(first - b'0')),
            ESCAPE => Self::of_escape(bytes),
            _ => Self::Ignored,
        }
    }

    /// What a read starting with escape means.
    ///
    /// Escape on its own leaves, which is why the fall-through is [`Self::Cancel`]
    /// rather than [`Self::Ignored`]: a person who pressed escape and nothing
    /// else has said they are done, and a sequence the runtime cannot read is the same
    /// press as far as it can tell.
    fn of_escape(bytes: &[u8]) -> Self {
        if bytes.len() < 3 || !matches!(bytes[1], b'[' | b'O') {
            return Self::Cancel;
        }
        match bytes[2] {
            b'A' => Self::Up,
            b'B' => Self::Down,
            _ => Self::Ignored,
        }
    }
}

/// Whether a read holds a whole escape sequence.
///
/// A reader asks this to know whether waiting for another byte is worth it. Two
/// bytes are never enough, a second byte that opens neither a CSI nor an SS3
/// sequence means the escape stands alone and there is nothing more coming, and
/// otherwise the sequence ends at the first letter or tilde.
#[must_use]
pub fn escape_sequence_complete(bytes: &[u8]) -> bool {
    if bytes.len() < 3 || bytes[0] != ESCAPE {
        return false;
    }
    if !matches!(bytes[1], b'[' | b'O') {
        return true;
    }
    let Some(&final_byte) = bytes.last() else {
        return false;
    };
    final_byte.is_ascii_uppercase() || final_byte == b'~'
}

/// What a key press did to the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TeamPress {
    /// The highlight moved, so the list is worth drawing again.
    Moved,
    /// A team was chosen, at this position in the list.
    Chose(usize),
    /// The person left without choosing one.
    Cancelled,
    /// The press changed nothing.
    Ignored,
}

/// Where the highlight is in a list of teams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TeamCursor {
    /// How many teams are on the list.
    count: NonZeroUsize,
    /// Which of them the highlight is on.
    selected: usize,
}

impl TeamCursor {
    /// A list of `count` teams, opened on the one at `start`.
    ///
    /// `start` is [`default_team_index`](crate::teams::default_team_index), the
    /// team the session already names. A position off the end of the list opens
    /// at the top, which is what a session naming a team the account no longer
    /// reaches gets.
    #[must_use]
    pub fn new(count: NonZeroUsize, start: usize) -> Self {
        Self {
            count,
            selected: if start < count.get() { start } else { 0 },
        }
    }

    /// Which team the highlight is on.
    #[must_use]
    pub const fn selected(self) -> usize {
        self.selected
    }

    /// How many teams are on the list.
    #[must_use]
    pub const fn count(self) -> NonZeroUsize {
        self.count
    }

    /// Takes one key press.
    ///
    /// A number past the end of the list changes nothing rather than leaving or
    /// clamping: the person pressed a digit for a row that is not there, and
    /// choosing a different row for them would sign them into somebody else's
    /// team.
    pub fn press(&mut self, key: TeamPickerKey) -> TeamPress {
        let count = self.count.get();
        match key {
            TeamPickerKey::Up => {
                self.selected = if self.selected == 0 {
                    count - 1
                } else {
                    self.selected - 1
                };
                TeamPress::Moved
            }
            TeamPickerKey::Down => {
                self.selected = if self.selected + 1 == count {
                    0
                } else {
                    self.selected + 1
                };
                TeamPress::Moved
            }
            TeamPickerKey::Enter => TeamPress::Chose(self.selected),
            TeamPickerKey::Cancel => TeamPress::Cancelled,
            TeamPickerKey::Number(number) if number >= 1 && number <= count => TeamPress::Chose(number - 1),
            TeamPickerKey::Number(_) | TeamPickerKey::Ignored => TeamPress::Ignored,
        }
    }
}

#[cfg(test)]
mod tests;
