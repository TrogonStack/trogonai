//! Which language a conversation is being held in, guessed from what was said.
//!
//! The guess refuses to choose between two scripts that appear equally often,
//! and hands back what the caller already believed instead. A message with no
//! letters in it at all does the same. Both of those are the same rule: a tag
//! is only replaced by evidence, and a tie is not evidence.
//!
//! Japanese and Korean are decided before anything is counted, because kana and
//! hangul each belong to one language, and a Japanese sentence carrying more han
//! characters than kana is still Japanese. Everything else is counted, because a
//! script is shared by many languages and the most that can be said is which
//! script it was, which is what the `und-` tags say.

use crate::constants::SCORED;
use trogonai_harness_types::ConversationLanguage;

/// A writing system a message can be written in.
///
/// Only the ones the runtime counts are here. A character in any other script is
/// evidence of nothing and is passed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Script {
    /// The Latin alphabet, including its accented letters.
    Latin,
    /// The Cyrillic alphabet.
    Cyrillic,
    /// The Arabic abjad, including its presentation forms.
    Arabic,
    /// The Hebrew abjad.
    Hebrew,
    /// The Devanagari abugida.
    Devanagari,
    /// The Thai abugida.
    Thai,
    /// The Greek alphabet.
    Greek,
    /// Hangul, which is written for Korean and nothing else.
    Hangul,
    /// Hiragana, which is written for Japanese and nothing else.
    Hiragana,
    /// Katakana, which is written for Japanese and nothing else.
    Katakana,
    /// Han characters, which several languages share.
    Han,
}

impl Script {
    /// How many scripts are counted, which is how wide a tally has to be.
    const COUNT: usize = 11;

    /// The script a character belongs to, when it belongs to a counted one.
    fn of(codepoint: char) -> Option<Self> {
        let point = codepoint as u32;
        if matches!(point, 0x41..=0x5A | 0x61..=0x7A | 0x00C0..=0x024F | 0x1E00..=0x1EFF) {
            return Some(Self::Latin);
        }
        if matches!(point, 0x0400..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F) {
            return Some(Self::Cyrillic);
        }
        if matches!(
            point,
            0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
        ) {
            return Some(Self::Arabic);
        }
        if matches!(point, 0x0590..=0x05FF) {
            return Some(Self::Hebrew);
        }
        if matches!(point, 0x0900..=0x097F | 0xA8E0..=0xA8FF) {
            return Some(Self::Devanagari);
        }
        if matches!(point, 0x0E00..=0x0E7F) {
            return Some(Self::Thai);
        }
        if matches!(point, 0x0370..=0x03FF | 0x1F00..=0x1FFF) {
            return Some(Self::Greek);
        }
        if matches!(
            point,
            0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF
        ) {
            return Some(Self::Hangul);
        }
        if matches!(point, 0x3040..=0x309F) {
            return Some(Self::Hiragana);
        }
        if matches!(point, 0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F) {
            return Some(Self::Katakana);
        }
        if matches!(
            point,
            0x3400..=0x4DBF
                | 0x4E00..=0x9FFF
                | 0xF900..=0xFAFF
                | 0x20000..=0x2A6DF
                | 0x2A700..=0x2B73F
                | 0x2B740..=0x2B81F
                | 0x2B820..=0x2CEAF
        ) {
            return Some(Self::Han);
        }
        None
    }
}

/// One of the tags this module answers with, which are all valid tags.
#[expect(
    clippy::expect_used,
    reason = "every tag this module spells is a short non-empty constant, well inside the length a language tag may have"
)]
fn tag(name: &'static str) -> ConversationLanguage {
    ConversationLanguage::new(name).expect("a script tag is a valid conversation language")
}

/// The language a message appears to be written in.
///
/// Answers `fallback` when the message carries no script the runtime counts, and when
/// two scripts appear exactly as often as each other.
#[must_use]
pub fn infer_conversation_language(text: &str, fallback: &ConversationLanguage) -> ConversationLanguage {
    let mut counts = [0usize; Script::COUNT];
    for codepoint in text.chars() {
        if let Some(script) = Script::of(codepoint) {
            counts[script as usize] += 1;
        }
    }

    if counts[Script::Hiragana as usize] + counts[Script::Katakana as usize] > 0 {
        return tag("ja");
    }
    if counts[Script::Hangul as usize] > 0 {
        return tag("ko");
    }

    let mut best_count = 0usize;
    let mut best: Option<&str> = None;
    let mut tied = false;
    for (script, name) in SCORED {
        let count = counts[script as usize];
        if count == 0 {
            continue;
        }
        if count > best_count {
            best_count = count;
            best = Some(name);
            tied = false;
            continue;
        }
        if count == best_count {
            tied = true;
        }
    }

    match best {
        Some(name) if !tied => tag(name),
        _ => fallback.clone(),
    }
}

#[cfg(test)]
#[path = "language_tests.rs"]
mod tests;
