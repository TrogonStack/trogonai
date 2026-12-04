//! Whole characters, assembled from however the bytes arrive.
//!
//! What it also carries is who was typing. The bytes of one character have to
//! reach one field: if focus moves mid-character, the half already read belongs
//! to nowhere, and saying so is the only way a caller can tell the person a
//! keystroke was lost rather than silently splicing it into the next field.

use trogonai_harness_text::utf8_sequence_len;

/// The field a byte was typed into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Owner {
    /// The message being composed for the model.
    Composer,
    /// The free-text answer to a question the agent asked.
    QuestionFreeform,
    /// The text amending a tool call awaiting approval.
    ApprovalAmendment,
}

impl Owner {
    /// What a trace line calls this field.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Composer => "composer",
            Self::QuestionFreeform => "question_freeform",
            Self::ApprovalAmendment => "approval_amendment",
        }
    }
}

/// One whole character, and the field it was typed into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scalar {
    owner: Owner,
    character: char,
}

impl Scalar {
    /// The field this character belongs to.
    #[must_use]
    pub const fn owner(self) -> Owner {
        self.owner
    }

    /// The character itself.
    #[must_use]
    pub const fn character(self) -> char {
        self.character
    }
}

/// Why bytes were thrown away instead of becoming a character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    /// The bytes were not a character: a stray continuation, an overlong
    /// encoding, a surrogate, or a sequence cut short by the next character.
    InvalidUtf8,
    /// Focus moved to another field before the character was whole.
    OwnerChanged,
}

/// Bytes that will never become a character, and who was typing them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dropped {
    reason: DropReason,
    owner: Owner,
    bytes: usize,
}

impl Dropped {
    /// Why the bytes were thrown away.
    #[must_use]
    pub const fn reason(self) -> DropReason {
        self.reason
    }

    /// The field the bytes were typed into.
    #[must_use]
    pub const fn owner(self) -> Owner {
        self.owner
    }

    /// How many bytes were thrown away.
    #[must_use]
    pub const fn bytes(self) -> usize {
        self.bytes
    }
}

/// What one byte amounted to.
///
/// Both halves can be present at once: a byte that abandons a half-read
/// character is itself the start of the next one, so the same step reports what
/// was lost and what arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Step {
    scalar: Option<Scalar>,
    dropped: Option<Dropped>,
}

impl Step {
    /// The character this byte completed, if it completed one.
    #[must_use]
    pub const fn scalar(self) -> Option<Scalar> {
        self.scalar
    }

    /// What this byte cost, if it cost anything.
    #[must_use]
    pub const fn dropped(self) -> Option<Dropped> {
        self.dropped
    }
}

/// Bytes of a character that has not arrived in full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pending {
    owner: Owner,
    bytes: usize,
}

impl Pending {
    /// The field the unfinished character was being typed into.
    #[must_use]
    pub const fn owner(self) -> Owner {
        self.owner
    }

    /// How many bytes of it had arrived.
    #[must_use]
    pub const fn bytes(self) -> usize {
        self.bytes
    }
}

/// A keyboard's bytes, turned into whole characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScalarStream {
    owner: Option<Owner>,
    bytes: [u8; 4],
    len: usize,
    expected: usize,
}

impl ScalarStream {
    /// A stream with nothing half-read.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            owner: None,
            bytes: [0; 4],
            len: 0,
            expected: 0,
        }
    }

    /// Whether a character is part-way read.
    #[must_use]
    pub const fn has_pending(&self) -> bool {
        self.len > 0
    }

    /// Throws away whatever is part-way read, and says what that was.
    ///
    /// A caller reaches for this when the field it was typed into is going away
    /// for reasons of its own: closing a prompt does not finish a character.
    pub fn reset(&mut self) -> Option<Pending> {
        let pending = self.owner.map(|owner| Pending { owner, bytes: self.len });
        self.clear();
        pending
    }

    /// Reads one byte typed into `owner`.
    pub fn advance(&mut self, owner: Owner, byte: u8) -> Step {
        if let Some(previous) = self.owner.filter(|previous| *previous != owner) {
            return self.abandon(DropReason::OwnerChanged, previous, owner, byte);
        }

        if self.len == 0 {
            return self.restart(owner, byte);
        }

        if !is_continuation(byte) {
            return self.abandon(DropReason::InvalidUtf8, owner, owner, byte);
        }

        self.bytes[self.len] = byte;
        self.len += 1;
        if self.len < self.expected {
            return Step::default();
        }

        let bytes = self.len;
        let character = core::str::from_utf8(&self.bytes[..bytes])
            .ok()
            .and_then(|text| text.chars().next());
        self.clear();
        match character {
            Some(character) => Step {
                scalar: Some(Scalar { owner, character }),
                dropped: None,
            },
            None => Step {
                scalar: None,
                dropped: Some(Dropped {
                    reason: DropReason::InvalidUtf8,
                    owner,
                    bytes,
                }),
            },
        }
    }

    /// Gives up on the half-read character and reads `byte` as a fresh start.
    fn abandon(&mut self, reason: DropReason, blamed: Owner, owner: Owner, byte: u8) -> Step {
        let abandoned = self.len;
        let mut step = self.restart(owner, byte);
        let interrupting = step.dropped.map_or(0, Dropped::bytes);
        step.dropped = Some(Dropped {
            reason,
            owner: blamed,
            bytes: abandoned + interrupting,
        });
        step
    }

    fn restart(&mut self, owner: Owner, byte: u8) -> Step {
        self.clear();
        let Some(expected) = utf8_sequence_len(byte) else {
            return Step {
                scalar: None,
                dropped: Some(Dropped {
                    reason: DropReason::InvalidUtf8,
                    owner,
                    bytes: 1,
                }),
            };
        };
        if expected == 1 {
            return Step {
                scalar: Some(Scalar {
                    owner,
                    character: char::from(byte),
                }),
                dropped: None,
            };
        }
        self.owner = Some(owner);
        self.bytes[0] = byte;
        self.len = 1;
        self.expected = expected;
        Step::default()
    }

    fn clear(&mut self) {
        *self = Self::new();
    }
}

const fn is_continuation(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

#[cfg(test)]
mod tests;
