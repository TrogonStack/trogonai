//! Tokenizing a search query and scoring how well fields match it.

mod constants;
pub use constants::{MAX_QUERY_BYTES, MAX_QUERY_TOKENS};

/// Why a query could not be prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PrepareError {
    /// The query exceeded [`MAX_QUERY_BYTES`].
    #[error("query too long")]
    QueryTooLong,
}

/// A query split into the tokens scoring consults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedQuery {
    raw: String,
    token_spans: Vec<(usize, usize)>,
}

impl PreparedQuery {
    /// The query text scoring started from.
    #[must_use]
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// The distinct tokens, in encounter order.
    pub fn tokens(&self) -> impl Iterator<Item = &str> + '_ {
        self.token_spans.iter().map(|&(start, end)| &self.raw[start..end])
    }

    /// Prepares a query for scoring.
    ///
    /// # Errors
    ///
    /// Returns [`PrepareError::QueryTooLong`] when `query` exceeds
    /// [`MAX_QUERY_BYTES`] or would produce more than [`MAX_QUERY_TOKENS`]
    /// distinct tokens.
    pub fn prepare(query: &str) -> Result<Self, PrepareError> {
        if query.len() > MAX_QUERY_BYTES {
            return Err(PrepareError::QueryTooLong);
        }

        let raw = query.to_owned();
        let mut token_spans = Vec::new();
        let mut start: Option<usize> = None;

        for (index, byte) in raw.bytes().enumerate() {
            if byte.is_ascii_alphanumeric() {
                if start.is_none() {
                    start = Some(index);
                }
                continue;
            }
            if let Some(token_start) = start.take() {
                append_token(&raw, &mut token_spans, token_start, index)?;
            }
        }
        if let Some(token_start) = start {
            append_token(&raw, &mut token_spans, token_start, raw.len())?;
        }

        Ok(Self { raw, token_spans })
    }
}

fn append_token(
    raw: &str,
    token_spans: &mut Vec<(usize, usize)>,
    start: usize,
    end: usize,
) -> Result<(), PrepareError> {
    let token = &raw[start..end];
    for &(existing_start, existing_end) in token_spans.iter() {
        if raw[existing_start..existing_end].eq_ignore_ascii_case(token) {
            return Ok(());
        }
    }
    if token_spans.len() >= MAX_QUERY_TOKENS {
        return Err(PrepareError::QueryTooLong);
    }
    token_spans.push((start, end));
    Ok(())
}

/// How well one candidate matched a prepared query.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Score {
    /// Whether the raw query contained a complete identity string.
    pub exact_identity: bool,
    /// How many query tokens matched a strong field as whole tokens.
    pub strong_hits: usize,
    /// How many query tokens matched a weak field as substrings.
    pub weak_hits: usize,
}

/// Scores one candidate against a prepared query.
///
/// Returns [`None`] when the query is non-empty and nothing matched.
#[must_use]
pub fn score(
    query: &PreparedQuery,
    exact_identities: &[&str],
    strong_fields: &[&str],
    weak_fields: &[&str],
) -> Option<Score> {
    let mut result = Score {
        exact_identity: contains_complete_identity(query.raw(), exact_identities),
        ..Score::default()
    };

    for token in query.tokens() {
        if contains_any_complete_token(strong_fields, token) {
            result.strong_hits = result.strong_hits.saturating_add(1);
        } else if contains_any_substring(weak_fields, token) {
            result.weak_hits = result.weak_hits.saturating_add(1);
        }
    }

    if !result.exact_identity && result.strong_hits == 0 && result.weak_hits == 0 && !query.raw().is_empty() {
        return None;
    }
    Some(result)
}

/// Compares two scores for ranking.
#[must_use]
pub fn order(a: Score, b: Score) -> std::cmp::Ordering {
    a.exact_identity
        .cmp(&b.exact_identity)
        .then_with(|| {
            a.strong_hits
                .saturating_add(a.weak_hits)
                .cmp(&b.strong_hits.saturating_add(b.weak_hits))
        })
        .then_with(|| a.strong_hits.cmp(&b.strong_hits))
}

/// Whether `raw` contains any complete identity token.
#[must_use]
pub fn contains_complete_identity(raw: &str, identities: &[&str]) -> bool {
    for (start, _) in raw.char_indices() {
        let suffix = &raw[start..];
        for identity in identities {
            if identity.is_empty() || identity.len() > suffix.len() {
                continue;
            }
            let end = identity.len();
            if !suffix[..end].eq_ignore_ascii_case(identity) {
                continue;
            }
            if start > 0 && is_identity_byte(raw.as_bytes()[start - 1]) {
                continue;
            }
            if start + end < raw.len() && is_identity_byte(raw.as_bytes()[start + end]) {
                continue;
            }
            return true;
        }
    }
    false
}

fn contains_any_complete_token(fields: &[&str], token: &str) -> bool {
    fields
        .iter()
        .any(|field| contains_complete_token_ignore_case(field, token))
}

fn contains_any_substring(fields: &[&str], token: &str) -> bool {
    fields.iter().any(|field| contains_ignore_case(field, token))
}

fn contains_complete_token_ignore_case(field: &str, token: &str) -> bool {
    if token.is_empty() || token.len() > field.len() {
        return false;
    }

    let field_bytes = field.as_bytes();
    let token_bytes = token.as_bytes();
    let mut start = 0;
    while start <= field.len() - token.len() {
        let end = start + token.len();
        if field_bytes[start..end].eq_ignore_ascii_case(token_bytes)
            && (start == 0 || !field_bytes[start - 1].is_ascii_alphanumeric())
            && (end == field.len() || !field_bytes[end].is_ascii_alphanumeric())
        {
            return true;
        }
        start += 1;
    }
    false
}

fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }

    let haystack_bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    let mut start = 0;
    while start <= haystack.len() - needle.len() {
        if haystack_bytes[start..start + needle.len()].eq_ignore_ascii_case(needle_bytes) {
            return true;
        }
        start += 1;
    }
    false
}

const fn is_identity_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

#[cfg(test)]
mod tests;
