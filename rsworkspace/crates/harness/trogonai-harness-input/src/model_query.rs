//! Model-name matching shared by picker selection, rendering and completion.

use trogonai_harness_text::menu_query::{Tier, model_rank};

/// How closely a model identifier matches a query, ordered from weakest to strongest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ModelMatch {
    /// At least one query word cannot match the identifier.
    None,
    /// Query word characters occur in order, anchored at an identifier word start.
    Fuzzy,
    /// Every query word occurs after ignoring punctuation.
    Words,
    /// The full query occurs verbatim, ignoring ASCII case.
    Substring,
    /// The short name starts with the literal query.
    ShortPrefix,
    /// The identifier starts with the literal query.
    Prefix,
    /// The short name equals the literal query.
    ShortExact,
    /// The identifier equals the literal query.
    Exact,
}

impl ModelMatch {
    /// Match classes in display order, excluding identifiers that do not match.
    pub const RANKED: [Self; 7] = [
        Self::Exact,
        Self::ShortExact,
        Self::Prefix,
        Self::ShortPrefix,
        Self::Substring,
        Self::Words,
        Self::Fuzzy,
    ];
}

/// A model-picker query whose words are normalized once for a catalog scan.
pub struct ModelQuery<'a> {
    query: trogonai_harness_text::menu_query::Query<'a>,
}

impl<'a> ModelQuery<'a> {
    /// Prepares a query against full provider-qualified identifiers.
    #[must_use]
    pub fn new(query: &'a str) -> Self {
        Self {
            query: trogonai_harness_text::menu_query::Query::new(query),
        }
    }

    /// Rates an identifier; every query word must match.
    #[must_use]
    pub fn rank(&self, id: &str) -> ModelMatch {
        match model_rank(&self.query, id) {
            None => ModelMatch::None,
            Some((Tier::Fuzzy, _)) => ModelMatch::Fuzzy,
            Some((Tier::Words, _)) => ModelMatch::Words,
            Some((Tier::Substring, _)) => ModelMatch::Substring,
            Some((Tier::Prefix, 0)) => ModelMatch::Prefix,
            Some((Tier::Prefix, _)) => ModelMatch::ShortPrefix,
            Some((Tier::Exact, 0)) => ModelMatch::Exact,
            Some((Tier::Exact, _)) => ModelMatch::ShortExact,
        }
    }
}
