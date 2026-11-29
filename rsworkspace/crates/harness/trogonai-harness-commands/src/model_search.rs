//! Ranking model ids against what somebody typed into the picker.

use trogonai_harness_text::ascii::contains_ignore_case;

mod constants;
use constants::{MAX_QUERY_TOKENS, SPLITTERS};

/// How well `id` answers `query`, higher being better, zero being not at all.
#[must_use]
pub fn fuzzy_model_score(id: &str, query: &str) -> i32 {
    if id.is_empty() || query.is_empty() {
        return 0;
    }

    if contains_ignore_case(id, query) {
        let bonus = i32::try_from(query.len().min(50)).unwrap_or(50);
        return if id.starts_with(query) || tail_matches(id, query) {
            120 + bonus
        } else {
            100 + bonus
        };
    }

    let tokens = split_query_tokens(query);
    if tokens.len() > 1 && tokens.iter().all(|token| contains_ignore_case(id, token)) {
        let count = i32::try_from(tokens.len()).unwrap_or(i32::MAX / 5);
        return 80 + count * 5;
    }

    let matched = subsequence_length(id, query);
    if matched == query.len() {
        let matched = i32::try_from(matched.min(20)).unwrap_or(20);
        return 40 + matched;
    }

    if tokens.iter().any(|token| contains_ignore_case(id, token)) {
        return 20;
    }

    0
}

/// The pieces of `query`, ignoring the characters it is split at.
#[must_use]
pub fn split_query_tokens(query: &str) -> Vec<&str> {
    query
        .split(SPLITTERS)
        .filter(|token| !token.is_empty())
        .take(MAX_QUERY_TOKENS)
        .collect()
}

/// Whether `candidate` is one of the characters a query is split at.
#[must_use]
pub fn is_splitter(candidate: char) -> bool {
    SPLITTERS.contains(&candidate)
}

/// Whether the part of `id` after its last `/` is exactly the query.
///
/// This is what makes `opus-4` rank a provider's own model above one that only
/// mentions it somewhere in the middle of a longer name.
fn tail_matches(id: &str, query: &str) -> bool {
    let tail = id.rsplit('/').next().unwrap_or(id);
    tail.eq_ignore_ascii_case(query)
}

/// How much of `query` appears in `id` in order.
fn subsequence_length(id: &str, query: &str) -> usize {
    let query = query.as_bytes();
    let mut matched = 0;
    for byte in id.bytes() {
        if matched < query.len() && byte.eq_ignore_ascii_case(&query[matched]) {
            matched += 1;
        }
    }
    matched
}

#[cfg(test)]
mod tests;
