//! Tokenizing a search query and scoring how well fields match it.

/// The longest query the preparer accepts.
pub const MAX_QUERY_BYTES: usize = 4 * 1024;

/// The most distinct tokens one query may carry.
///
/// Distinct tokens require at least one byte each and a separator between them.
pub const MAX_QUERY_TOKENS: usize = MAX_QUERY_BYTES.div_ceil(2);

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
mod tests {
    use super::*;

    #[test]
    fn prepared_queries_accept_long_requests_within_the_byte_bound() {
        let query = "workflow ".repeat(100);
        let prepared = PreparedQuery::prepare(&query).expect("within bound");
        assert_eq!(prepared.raw(), query);
        assert_eq!(prepared.tokens().count(), 1);
    }

    #[test]
    fn prepared_queries_enforce_bounds_and_deduplicate_case_insensitively() {
        let prepared = PreparedQuery::prepare("GitHub github GITHUB issue").expect("valid");
        let tokens: Vec<_> = prepared.tokens().collect();
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0], "GitHub");
        assert_eq!(tokens[1], "issue");

        assert!(PreparedQuery::prepare(&"a".repeat(MAX_QUERY_BYTES)).is_ok());
        assert_eq!(
            PreparedQuery::prepare(&"a".repeat(MAX_QUERY_BYTES + 1)),
            Err(PrepareError::QueryTooLong)
        );

        let max_tokens = "a ".repeat(MAX_QUERY_TOKENS);
        assert!(PreparedQuery::prepare(&max_tokens).is_ok());
        assert_eq!(
            PreparedQuery::prepare(&(max_tokens.clone() + "a")),
            Err(PrepareError::QueryTooLong)
        );
    }

    #[test]
    fn scores_preserve_exact_punctuation_identities_and_fuzzy_partial_matches() {
        let identities = ["read/file"];
        let strong = ["read/file"];
        let weak = ["Read a file from the workspace"];

        let exact_query = PreparedQuery::prepare("please use read/file now").expect("valid");
        let exact = score(&exact_query, &identities, &strong, &weak).expect("matched");
        assert!(exact.exact_identity);

        let separated_query = PreparedQuery::prepare("please use read file now").expect("valid");
        let separated = score(&separated_query, &identities, &strong, &weak).expect("matched");
        assert!(!separated.exact_identity);

        let partial_query = PreparedQuery::prepare("please use read/files now").expect("valid");
        let partial = score(&partial_query, &identities, &strong, &weak).expect("matched");
        assert!(!partial.exact_identity);
        assert!(partial.strong_hits > 0);
    }

    #[test]
    fn scores_count_distinct_strong_and_weak_hits_with_stable_ordering() {
        let no_identities: [&str; 0] = [];
        let strong = ["brave web search"];
        let weak = ["Find current public information"];

        let query = PreparedQuery::prepare("web public public unrelated").expect("valid");
        let relevance = score(&query, &no_identities, &strong, &weak).expect("matched");
        assert_eq!(relevance.strong_hits, 1);
        assert_eq!(relevance.weak_hits, 1);

        let empty_query = PreparedQuery::prepare("").expect("valid");
        assert_eq!(
            score(&empty_query, &no_identities, &strong, &weak),
            Some(Score::default())
        );

        let irrelevant_query = PreparedQuery::prepare("calendar").expect("valid");
        assert!(score(&irrelevant_query, &no_identities, &strong, &weak).is_none());

        assert_eq!(
            order(
                Score {
                    exact_identity: true,
                    ..Score::default()
                },
                Score {
                    strong_hits: 64,
                    ..Score::default()
                }
            ),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            order(
                Score {
                    strong_hits: 1,
                    ..Score::default()
                },
                Score {
                    weak_hits: 64,
                    ..Score::default()
                }
            ),
            std::cmp::Ordering::Less
        );
        assert_eq!(order(relevance, relevance), std::cmp::Ordering::Equal);

        let large = Score {
            strong_hits: 65_536,
            ..Score::default()
        };
        assert_eq!(
            order(
                large,
                Score {
                    strong_hits: 65_535,
                    ..Score::default()
                }
            ),
            std::cmp::Ordering::Greater
        );
    }

    #[test]
    fn strong_fields_require_complete_normalized_query_tokens() {
        let query = PreparedQuery::prepare("send an email").expect("valid");
        let no_identities: [&str; 0] = [];
        let analysis_names = ["analysis-tools"];
        let analysis_descriptions = ["Analyze local source code"];
        let mail_names = ["mail-helper"];
        let mail_descriptions = ["Send email messages to recipients"];

        let analysis = score(&query, &no_identities, &analysis_names, &analysis_descriptions).expect("matched");
        let mail = score(&query, &no_identities, &mail_names, &mail_descriptions).expect("matched");

        assert_eq!(analysis.strong_hits, 0);
        assert_eq!(analysis.weak_hits, 1);
        assert_eq!(mail.weak_hits, 2);
        assert_eq!(order(mail, analysis), std::cmp::Ordering::Greater);

        let ui_query = PreparedQuery::prepare("ui").expect("valid");
        let ui_names = ["terminal-ui-review"];
        assert_eq!(
            score(&ui_query, &no_identities, &ui_names, &[])
                .expect("matched")
                .strong_hits,
            1
        );
    }

    #[test]
    fn matched_query_coverage_precedes_strong_field_tie_breaking() {
        let query = PreparedQuery::prepare("send email").expect("valid");
        let no_identities: [&str; 0] = [];
        let one_name_match = score(&query, &no_identities, &["send-tool"], &[]).expect("matched");
        let two_description_matches = score(
            &query,
            &no_identities,
            &["mail-helper"],
            &["Send email messages to recipients"],
        )
        .expect("matched");

        assert_eq!(one_name_match.strong_hits, 1);
        assert_eq!(two_description_matches.weak_hits, 2);
        assert_eq!(
            order(two_description_matches, one_name_match),
            std::cmp::Ordering::Greater
        );

        let equal_coverage_strong = Score {
            exact_identity: false,
            strong_hits: 1,
            weak_hits: 1,
        };
        let equal_coverage_weak = Score {
            exact_identity: false,
            weak_hits: 2,
            ..Score::default()
        };
        assert_eq!(
            order(equal_coverage_strong, equal_coverage_weak),
            std::cmp::Ordering::Greater
        );
    }
}
