//! Bounded name matching for interactive menus, with literal-only prose fields.

use crate::ascii::contains_ignore_case;

/// The strongest match an item's advertised fields provide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Characters occur in order from a name word boundary.
    Fuzzy,
    /// Every query word occurs after ignoring name punctuation.
    Words,
    /// A field contains the complete literal query.
    Substring,
    /// A name starts with the literal query.
    Prefix,
    /// A name equals the literal query.
    Exact,
}

/// A searchable field and its matching policy.
#[derive(Clone, Copy)]
pub struct Field<'a> {
    text: &'a str,
    name: bool,
}

impl<'a> Field<'a> {
    /// An advertised identifier or short label.
    #[must_use]
    pub const fn name(text: &'a str) -> Self {
        Self { text, name: true }
    }
    /// Prose or a path, matched only as typed.
    #[must_use]
    pub const fn text(text: &'a str) -> Self {
        Self { text, name: false }
    }
}

/// Prepared query. Pasted text beyond 64 characters uses only literal matching.
pub struct Query<'a> {
    literal: &'a str,
    words: Vec<Word<'a>>,
}

struct Word<'a> {
    literal: &'a str,
    chars: Vec<char>,
}

impl<'a> Query<'a> {
    /// Prepare bounded query words without removing UTF-8 characters.
    #[must_use]
    pub fn new(query: &'a str) -> Self {
        let literal = query.trim_matches([' ', '\t', '\r', '\n']);
        let words = if literal.chars().take(65).count() <= 64 {
            literal
                .split([' ', '\t', '\r', '\n'])
                .map(|literal| Word {
                    literal,
                    chars: literal.chars().filter(|c| word_char(*c)).map(fold).collect(),
                })
                .filter(|word| !word.chars.is_empty())
                .collect()
        } else {
            Vec::new()
        };
        Self { literal, words }
    }

    /// Best tier and earliest field at that tier; every query word must match.
    #[must_use]
    pub fn rank(&self, fields: &[Field<'_>]) -> Option<(Tier, usize)> {
        if fields.is_empty() {
            return None;
        }
        if self.literal.is_empty() {
            return Some((Tier::Exact, 0));
        }
        let mut best = None;
        for (index, field) in fields.iter().enumerate() {
            if field.text.len() < self.literal.len() {
                continue;
            }
            let tier = if field.name
                && field.text.as_bytes()[..self.literal.len()].eq_ignore_ascii_case(self.literal.as_bytes())
            {
                Some(if field.text.len() == self.literal.len() {
                    Tier::Exact
                } else {
                    Tier::Prefix
                })
            } else if contains_ignore_case(field.text, self.literal) {
                Some(Tier::Substring)
            } else {
                None
            };
            if let Some(tier) = tier
                && best.is_none_or(|(old, _)| tier > old)
            {
                best = Some((tier, index));
            }
        }
        if best.is_some() {
            return best;
        }
        if self.words.is_empty() {
            return None;
        }
        let mut tier = Tier::Words;
        let mut first_field = usize::MAX;
        for word in &self.words {
            let mut found = None;
            for (index, field) in fields.iter().enumerate() {
                let matches = if field.name {
                    name_run(field.text, &word.chars)
                } else {
                    contains_ignore_case(field.text, word.literal)
                };
                if matches {
                    found = Some((Tier::Words, index));
                    break;
                }
            }
            if found.is_none() {
                found = fields
                    .iter()
                    .enumerate()
                    .find(|(_, field)| field.name && name_subsequence(field.text, &word.chars))
                    .map(|(index, _)| (Tier::Fuzzy, index));
            }
            let (word_tier, index) = found?;
            tier = tier.min(word_tier);
            first_field = first_field.min(index);
        }
        Some((tier, first_field))
    }
}
/// Match a provider-qualified identifier and its short model name together.
#[must_use]
pub fn model_rank(query: &Query<'_>, id: &str) -> Option<(Tier, usize)> {
    let short = id.rsplit_once('/').map_or(id, |(_, short)| short);
    query.rank(&[Field::name(id), Field::name(short)])
}

fn word_char(c: char) -> bool {
    !c.is_ascii() || c.is_ascii_alphanumeric()
}
fn fold(c: char) -> char {
    c.to_ascii_lowercase()
}

fn name_run(text: &str, word: &[char]) -> bool {
    text.char_indices().any(|(start, c)| {
        word_char(c)
            && text[start..]
                .chars()
                .filter(|c| word_char(*c))
                .map(fold)
                .take(word.len())
                .eq(word.iter().copied())
    })
}

fn name_subsequence(text: &str, word: &[char]) -> bool {
    let mut characters = text.chars();
    let mut previous: Option<char> = None;
    let anchored = characters.by_ref().any(|c| {
        let boundary =
            previous.is_none_or(|before| !word_char(before) || before.is_ascii_digit() != c.is_ascii_digit());
        previous = Some(c);
        boundary && fold(c) == word[0]
    });
    if !anchored {
        return false;
    }
    let mut wanted = word[1..].iter().copied();
    let mut next = wanted.next();
    for character in characters.filter(|c| word_char(*c)).map(fold) {
        if next == Some(character) {
            next = wanted.next();
        }
        if next.is_none() {
            return true;
        }
    }
    next.is_none()
}

/// Preserve base order and prefer literal hits whenever the eligible list has any.
#[must_use]
pub fn filter_floor(matches: impl Iterator<Item = Option<(Tier, usize)>>) -> Tier {
    if matches.flatten().any(|(tier, _)| tier >= Tier::Substring) {
        Tier::Substring
    } else {
        Tier::Fuzzy
    }
}
