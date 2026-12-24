//! The API key somebody is in the middle of typing.

use crate::secret::SecretBytes;

mod constants;
pub use constants::{
    MAX_API_KEY_ENTRY_BYTES, MAX_API_KEY_MASK_GLYPHS, MAX_MANUAL_CODE_BYTES, MAX_MANUAL_CODE_MASK_GLYPHS,
};

/// What a typed byte did to an entry field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Keystroke {
    /// The byte became part of what is being typed.
    Accepted,
    /// The field is the one being typed into, and this byte changed nothing.
    Ignored,
}

/// An API key partway through being typed.
///
/// Holds no allocation until the first byte arrives and gives the allocation up
/// the moment the field is done with, so a key is not resident for the whole of
/// a session that once visited the entry screen.
#[derive(Debug, Default)]
pub struct ApiKeyEntry {
    key: SecretBytes,
}

impl ApiKeyEntry {
    /// A field nobody has typed into.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes one byte from the keyboard.
    ///
    /// A control byte and a byte past the ceiling are both ignored rather than
    /// passed on: this field is the one being typed into, and a key press it
    /// cannot use is still a key press meant for it and not for whatever is
    /// behind it.
    pub fn push(&mut self, byte: u8) -> Keystroke {
        if self.key.len() >= MAX_API_KEY_ENTRY_BYTES {
            return Keystroke::Ignored;
        }
        if byte < 0x20 || byte == 0x7f {
            return Keystroke::Ignored;
        }
        self.key.reserve(MAX_API_KEY_ENTRY_BYTES);
        self.key.push(byte);
        Keystroke::Accepted
    }

    /// Removes the last byte typed.
    ///
    /// A byte and not a character, because a key is not text: it is whatever the
    /// provider issued, and the person deleting is undoing one press of one key.
    pub fn delete(&mut self) -> Keystroke {
        match self.key.pop() {
            Some(_) => Keystroke::Accepted,
            None => Keystroke::Ignored,
        }
    }

    /// How many bytes have been typed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.key.len()
    }

    /// Whether nothing has been typed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.key.is_empty()
    }

    /// How many mask characters the field is drawn as.
    #[must_use]
    pub fn mask_count(&self) -> usize {
        self.key.len().min(MAX_API_KEY_MASK_GLYPHS)
    }

    /// Hands the key over to whoever is going to save it, leaving the field empty.
    ///
    /// The key moves rather than being copied, so there is one of it to overwrite
    /// and the field is not left holding a second.
    #[must_use]
    pub fn take(&mut self) -> SecretBytes {
        std::mem::take(&mut self.key)
    }

    /// Forgets what was typed, overwriting it.
    pub fn clear(&mut self) {
        self.key = SecretBytes::empty();
    }
}

/// A manual authorization code partway through being typed.
///
/// Browser-login flows let a person paste the code from the other screen instead of waiting on
/// a redirect; the rules match the API key field except that control bytes are ignored rather
/// than claiming the press, because this field shares the keyboard with the sign-in screen
/// behind it.
#[derive(Debug, Default)]
pub struct ManualCodeEntry {
    code: SecretBytes,
}

impl ManualCodeEntry {
    /// A field nobody has typed into.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes one byte from the keyboard.
    ///
    /// A control byte and a byte past the ceiling are both ignored rather than
    /// passed on: this field is the one being typed into when it is visible,
    /// and a press it cannot use is still meant for it and not for whatever is
    /// behind it.
    pub fn push(&mut self, byte: u8) -> Keystroke {
        if self.code.len() >= MAX_MANUAL_CODE_BYTES {
            return Keystroke::Ignored;
        }
        if byte <= 0x20 || byte > 0x7e {
            return Keystroke::Ignored;
        }
        self.code.reserve(MAX_MANUAL_CODE_BYTES);
        self.code.push(byte);
        Keystroke::Accepted
    }

    /// Removes the last byte typed.
    pub fn delete(&mut self) -> Keystroke {
        match self.code.pop() {
            Some(_) => Keystroke::Accepted,
            None => Keystroke::Ignored,
        }
    }

    /// Replaces what was typed with one trimmed string.
    pub fn replace(&mut self, input: &str) -> bool {
        let code = input.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
        if code.is_empty() || code.len() > MAX_MANUAL_CODE_BYTES {
            return false;
        }
        if !code.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
            return false;
        }
        self.code = SecretBytes::empty();
        self.code.reserve(MAX_MANUAL_CODE_BYTES);
        for byte in code.bytes() {
            self.code.push(byte);
        }
        true
    }

    /// How many mask characters the field is drawn as.
    #[must_use]
    pub fn mask_count(&self) -> usize {
        self.code.len().min(MAX_MANUAL_CODE_MASK_GLYPHS)
    }

    /// Whether nothing has been typed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.code.is_empty()
    }

    /// Hands the code over to whoever is going to submit it, leaving the field empty.
    #[must_use]
    pub fn take(&mut self) -> SecretBytes {
        std::mem::take(&mut self.code)
    }

    /// Forgets what was typed, overwriting it.
    pub fn clear(&mut self) {
        self.code = SecretBytes::empty();
    }
}

#[cfg(test)]
mod manual_code_tests;
