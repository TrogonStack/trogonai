//! Ranking skills and MCP tools against a search query.

use crate::lexical_relevance::{self, PreparedQuery};

/// The default page size when a caller does not specify one.
pub const DEFAULT_LIMIT: usize = 5;

/// The largest page a caller may request.
pub const MAX_LIMIT: usize = 20;

/// The longest continuation cursor the retriever accepts.
pub const MAX_CURSOR_BYTES: usize = 160;

const PRIMARY_WEIGHT: f64 = 3.0;
const K1: f64 = 1.2;
const B: f64 = 0.75;
const MIN_SECONDARY_EVIDENCE_TOKEN_BYTES: usize = 4;
const RARE_SHORT_TOKEN_CATALOG_DIVISOR: usize = 32;

/// Which capability families a request may include.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    /// Skills and MCP tools.
    #[default]
    All,
    /// Skills only.
    Skill,
    /// MCP tools only.
    Mcp,
}

impl Kind {
    /// Whether this kind filter includes `domain`.
    #[must_use]
    pub fn includes(self, domain: Domain) -> bool {
        match self {
            Self::All => true,
            Self::Skill => domain == Domain::Skill,
            Self::Mcp => domain == Domain::Mcp,
        }
    }
}

/// Which catalog a retrieval pass runs over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Domain {
    /// A skill entry.
    Skill,
    /// An MCP tool entry.
    Mcp,
}

/// How secondary-field hits are treated when scoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RelevancePolicy {
    /// Secondary evidence may come from corpus-wide description terms.
    #[default]
    Compatible,
    /// Secondary evidence must be distinctive unless the request is server-scoped.
    Intent,
}

/// What a caller asked to retrieve.
#[derive(Debug, Clone)]
pub struct Request<'query> {
    /// The prepared query to score against.
    pub query: &'query PreparedQuery,
    /// Which capability families to include.
    pub kind: Kind,
    /// When set, inventory mode lists tools from one MCP server.
    pub server: Option<&'query str>,
    /// How many matches to return in this page.
    pub limit: usize,
    /// A continuation cursor from a previous page.
    pub cursor: Option<&'query str>,
    /// How secondary-field evidence is filtered.
    pub relevance_policy: RelevancePolicy,
}

impl<'query> Request<'query> {
    /// Checks that the request is well formed before retrieval runs.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] when any field combination is invalid.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.limit == 0 || self.limit > MAX_LIMIT {
            return Err(ValidationError::InvalidLimit);
        }
        if let Some(server) = self.server {
            if server.is_empty() {
                return Err(ValidationError::InvalidServer);
            }
            if self.kind == Kind::Skill {
                return Err(ValidationError::ServerRequiresMcp);
            }
        }
        if self.query.raw().is_empty() && self.server.is_none() {
            return Err(ValidationError::QueryOrServerRequired);
        }
        if let Some(cursor) = self.cursor {
            if cursor.is_empty() || cursor.len() > MAX_CURSOR_BYTES {
                return Err(ValidationError::InvalidCursor);
            }
            if self.kind == Kind::All && self.server.is_none() {
                return Err(ValidationError::CursorRequiresDomain);
            }
        }
        Ok(())
    }

    /// Whether this request includes documents from `domain`.
    #[must_use]
    pub fn includes(&self, domain: Domain) -> bool {
        if self.server.is_some() && domain == Domain::Skill {
            return false;
        }
        self.kind.includes(domain)
    }
}

/// Why a request failed validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    /// Neither a query nor a server filter was provided.
    #[error("a query or server filter is required")]
    QueryOrServerRequired,
    /// The page size is zero or above [`MAX_LIMIT`].
    #[error("limit must be between 1 and {MAX_LIMIT}")]
    InvalidLimit,
    /// A server filter was empty.
    #[error("server filter must not be empty")]
    InvalidServer,
    /// A server filter was given with a skill-only kind.
    #[error("server filter requires MCP kind")]
    ServerRequiresMcp,
    /// A cursor was given without narrowing the domain.
    #[error("cursor requires a domain filter")]
    CursorRequiresDomain,
    /// A cursor was empty or too long.
    #[error("cursor is invalid")]
    InvalidCursor,
}

/// One searchable capability in a catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// Slash identities and tool names matched as complete tokens.
    pub identities: [String; 2],
    /// The stable sort key for tie-breaking.
    pub stable_key: String,
    /// Strong match fields, such as names and namespaces.
    pub primary: [String; 4],
    /// Additional strong fields beyond the fixed array.
    pub primary_extra: Vec<String>,
    /// Weak match fields, such as descriptions.
    pub secondary: [String; 3],
}

impl Document {
    /// Builds a document from borrowed field slices.
    #[must_use]
    pub fn new(
        identities: [&str; 2],
        stable_key: &str,
        primary: [&str; 4],
        primary_extra: &[&str],
        secondary: [&str; 3],
    ) -> Self {
        Self {
            identities: identities.map(String::from),
            stable_key: stable_key.to_owned(),
            primary: primary.map(String::from),
            primary_extra: primary_extra.iter().map(|field| (*field).to_owned()).collect(),
            secondary: secondary.map(String::from),
        }
    }
}

/// One match in a retrieval page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    /// Which document in the input slice matched.
    pub document_index: usize,
    /// Whether the match cleared the relevance floor.
    pub clear_match: bool,
}

/// One page of ranked matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// The matches in this page.
    pub matches: Vec<Match>,
    /// How many documents matched in total.
    pub total_matches: usize,
    /// Where this page begins in the full ranking.
    pub start_offset: usize,
    fingerprint: u64,
    request_hash: u64,
    domain: Domain,
}

impl Page {
    /// Returns an owned continuation cursor after the retained prefix.
    ///
    /// `None` means the retained prefix reaches the final match.
    ///
    /// # Errors
    ///
    /// Returns [`RetrieveError::InvalidRetainedCount`] when `retained_count`
    /// exceeds the number of matches in this page.
    pub fn cursor_after(&self, retained_count: usize) -> Result<Option<String>, RetrieveError> {
        if retained_count > self.matches.len() {
            return Err(RetrieveError::InvalidRetainedCount);
        }
        let next_offset = self
            .start_offset
            .checked_add(retained_count)
            .ok_or(RetrieveError::InvalidRetainedCount)?;
        if next_offset >= self.total_matches {
            return Ok(None);
        }
        Ok(Some(render_cursor(
            self.domain,
            self.fingerprint,
            self.request_hash,
            next_offset,
        )))
    }
}

/// Why retrieval failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RetrieveError {
    /// The continuation cursor could not be parsed.
    #[error("cursor is invalid")]
    InvalidCursor,
    /// The catalog changed since the cursor was issued.
    #[error("cursor is stale")]
    StaleCursor,
    /// A page asked for more matches than were retained.
    #[error("retained count exceeds page size")]
    InvalidRetainedCount,
}

#[derive(Debug, Clone, Copy)]
struct Ranked {
    document_index: usize,
    exact_identity: bool,
    score: f64,
    primary_hits: u8,
    secondary_hits: u8,
}

#[derive(Debug, Clone, Copy)]
struct CorpusStats {
    primary_average_length: f64,
    secondary_average_length: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cursor {
    domain: Domain,
    fingerprint: u64,
    request_hash: u64,
    offset: usize,
}

/// Ranks documents in `documents` and returns one page for `domain`.
///
/// # Errors
///
/// Returns [`RetrieveError`] when the cursor is invalid or stale.
pub fn retrieve(request: &Request<'_>, domain: Domain, documents: &[Document]) -> Result<Page, RetrieveError> {
    let fingerprint = catalog_fingerprint(documents);
    let request_hash = request_hash(request, domain);
    let start_offset = if let Some(raw_cursor) = request.cursor {
        let parsed = parse_cursor(raw_cursor)?;
        if parsed.domain != domain || parsed.request_hash != request_hash {
            return Err(RetrieveError::InvalidCursor);
        }
        if parsed.fingerprint != fingerprint {
            return Err(RetrieveError::StaleCursor);
        }
        parsed.offset
    } else {
        0
    };

    let mut ranked = vec![
        Ranked {
            document_index: 0,
            exact_identity: false,
            score: 0.0,
            primary_hits: 0,
            secondary_hits: 0,
        };
        documents.len()
    ];
    let mut ranked_count = 0;
    let stats = corpus_stats(documents);
    let query_tokens: Vec<&str> = request.query.tokens().collect();
    let document_frequencies: Vec<usize> = query_tokens
        .iter()
        .map(|token| corpus_document_frequency(documents, token))
        .collect();

    for (document_index, document) in documents.iter().enumerate() {
        let identity_fields: Vec<&str> = document.identities.iter().map(String::as_str).collect();
        let exact_identity = lexical_relevance::contains_complete_identity(request.query.raw(), &identity_fields)
            || lexical_relevance::contains_complete_identity(request.query.raw(), &[document.primary[0].as_str()]);
        let mut primary_hits = 0_u8;
        let mut secondary_hits = 0_u8;
        let mut score = 0.0;
        let primary_length = primary_length(document);
        let secondary_length = secondary_length(document);

        for (token_index, token) in query_tokens.iter().enumerate() {
            let primary_tf = primary_term_frequency(document, token);
            let secondary_tf = secondary_term_frequency(document, token);
            if primary_tf > 0 {
                primary_hits = primary_hits.saturating_add(1);
            }
            if secondary_tf > 0
                && secondary_token_provides_evidence(
                    token,
                    document_frequencies[token_index],
                    documents.len(),
                    request.relevance_policy,
                    request.server.is_some(),
                )
            {
                secondary_hits = secondary_hits.saturating_add(1);
            }
            if primary_tf == 0 && secondary_tf == 0 {
                continue;
            }

            let idf = inverse_document_frequency(documents.len(), document_frequencies[token_index]);
            score += idf
                * (PRIMARY_WEIGHT * bm25_term(primary_tf, primary_length, stats.primary_average_length)
                    + bm25_term(secondary_tf, secondary_length, stats.secondary_average_length));
        }

        let inventory = request.query.raw().is_empty();
        let clear = clear_match(query_tokens.len(), exact_identity, primary_hits, secondary_hits);
        if !inventory && !clear {
            continue;
        }
        ranked[ranked_count] = Ranked {
            document_index,
            exact_identity,
            score,
            primary_hits,
            secondary_hits,
        };
        ranked_count += 1;
    }

    let ranked_slice = &mut ranked[..ranked_count];
    if request.query.raw().is_empty() {
        ranked_slice.sort_by(|lhs, rhs| less_stable_key(documents, lhs.document_index, rhs.document_index));
    } else {
        ranked_slice.sort_by(|lhs, rhs| less_relevance(documents, lhs, rhs));
    }

    if start_offset > ranked_count {
        return Err(RetrieveError::InvalidCursor);
    }
    let end = start_offset.saturating_add(request.limit).min(ranked_count);
    let page_matches: Vec<Match> = ranked_slice[start_offset..end]
        .iter()
        .map(|ranked_match| Match {
            document_index: ranked_match.document_index,
            clear_match: clear_match(
                query_tokens.len(),
                ranked_match.exact_identity,
                ranked_match.primary_hits,
                ranked_match.secondary_hits,
            ),
        })
        .collect();

    Ok(Page {
        matches: page_matches,
        total_matches: ranked_count,
        start_offset,
        fingerprint,
        request_hash,
        domain,
    })
}

fn corpus_stats(documents: &[Document]) -> CorpusStats {
    if documents.is_empty() {
        return CorpusStats {
            primary_average_length: 1.0,
            secondary_average_length: 1.0,
        };
    }
    let mut primary_total = 0_usize;
    let mut secondary_total = 0_usize;
    for document in documents {
        primary_total = primary_total.saturating_add(primary_length(document));
        secondary_total = secondary_total.saturating_add(secondary_length(document));
    }
    let count = documents.len() as f64;
    CorpusStats {
        primary_average_length: (primary_total as f64 / count).max(1.0),
        secondary_average_length: (secondary_total as f64 / count).max(1.0),
    }
}

fn inverse_document_frequency(document_count: usize, document_frequency: usize) -> f64 {
    let count = document_count as f64;
    let frequency = document_frequency as f64;
    (1.0 + (count - frequency + 0.5) / (frequency + 0.5)).ln()
}

fn bm25_term(term_frequency: usize, document_length: usize, average_length: f64) -> f64 {
    if term_frequency == 0 {
        return 0.0;
    }
    let tf = term_frequency as f64;
    let length = document_length as f64;
    let normalization = 1.0 - B + B * length / average_length;
    tf * (K1 + 1.0) / (tf + K1 * normalization)
}

fn corpus_document_frequency(documents: &[Document], token: &str) -> usize {
    documents
        .iter()
        .filter(|document| primary_term_frequency(document, token) > 0 || secondary_term_frequency(document, token) > 0)
        .count()
}

fn primary_term_frequency(document: &Document, token: &str) -> usize {
    let mut count = 0_usize;
    for field in document.primary.iter().chain(document.primary_extra.iter()) {
        count = count.saturating_add(term_frequency(field, token));
    }
    count
}

fn secondary_term_frequency(document: &Document, token: &str) -> usize {
    document
        .secondary
        .iter()
        .map(|field| term_frequency(field, token))
        .sum()
}

fn secondary_token_provides_evidence(
    token: &str,
    document_frequency: usize,
    document_count: usize,
    relevance_policy: RelevancePolicy,
    server_scoped: bool,
) -> bool {
    if token.len() < MIN_SECONDARY_EVIDENCE_TOKEN_BYTES {
        return document_frequency <= document_count / RARE_SHORT_TOKEN_CATALOG_DIVISOR;
    }
    relevance_policy == RelevancePolicy::Compatible || server_scoped || document_frequency < document_count
}

fn clear_match(query_token_count: usize, exact_identity: bool, primary_hits: u8, secondary_hits: u8) -> bool {
    exact_identity || (query_token_count == 1 && primary_hits > 0) || primary_hits.saturating_add(secondary_hits) >= 2
}

fn primary_length(document: &Document) -> usize {
    document
        .primary
        .iter()
        .chain(document.primary_extra.iter())
        .map(|field| token_count(field))
        .sum()
}

fn secondary_length(document: &Document) -> usize {
    document.secondary.iter().map(|field| token_count(field)).sum()
}

fn token_count(text: &str) -> usize {
    let mut count = 0_usize;
    let mut in_token = false;
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() {
            if !in_token {
                count = count.saturating_add(1);
            }
            in_token = true;
        } else {
            in_token = false;
        }
    }
    count
}

fn term_frequency(text: &str, token: &str) -> usize {
    if token.is_empty() || token.len() > text.len() {
        return 0;
    }
    let text_bytes = text.as_bytes();
    let token_bytes = token.as_bytes();
    let mut count = 0_usize;
    let mut start = 0_usize;
    while start <= text.len().saturating_sub(token.len()) {
        let end = start + token.len();
        if !text_bytes[start..end].eq_ignore_ascii_case(token_bytes) {
            start = start.saturating_add(1);
            continue;
        }
        if start > 0 && text_bytes[start - 1].is_ascii_alphanumeric() {
            start = start.saturating_add(1);
            continue;
        }
        if end < text.len() && text_bytes[end].is_ascii_alphanumeric() {
            start = start.saturating_add(1);
            continue;
        }
        count = count.saturating_add(1);
        start = end;
    }
    count
}

fn less_relevance(documents: &[Document], lhs: &Ranked, rhs: &Ranked) -> std::cmp::Ordering {
    match (lhs.exact_identity, rhs.exact_identity) {
        (true, false) => return std::cmp::Ordering::Less,
        (false, true) => return std::cmp::Ordering::Greater,
        _ => {}
    }
    match lhs.score.total_cmp(&rhs.score) {
        std::cmp::Ordering::Equal => {}
        ordering => return ordering.reverse(),
    }
    match lhs.primary_hits.cmp(&rhs.primary_hits) {
        std::cmp::Ordering::Equal => {}
        ordering => return ordering.reverse(),
    }
    less_stable_key(documents, lhs.document_index, rhs.document_index)
}

fn less_stable_key(documents: &[Document], lhs_index: usize, rhs_index: usize) -> std::cmp::Ordering {
    let lhs = documents[lhs_index].stable_key.as_bytes();
    let rhs = documents[rhs_index].stable_key.as_bytes();
    let shared = lhs.len().min(rhs.len());
    for index in 0..shared {
        let lhs_lower = lhs[index].to_ascii_lowercase();
        let rhs_lower = rhs[index].to_ascii_lowercase();
        match lhs_lower.cmp(&rhs_lower) {
            std::cmp::Ordering::Equal => {}
            ordering => return ordering,
        }
    }
    match lhs.len().cmp(&rhs.len()) {
        std::cmp::Ordering::Equal => {}
        ordering => return ordering,
    }
    lhs_index.cmp(&rhs_index)
}

fn catalog_fingerprint(documents: &[Document]) -> u64 {
    let mut xor_digest = 0_u64;
    let mut sum_digest = 0_u64;
    for document in documents {
        let mut hash = Wyhash::new(0x6361_7061_6269_6c69);
        update_hash_field(&mut hash, &document.stable_key);
        for field in document.identities.iter() {
            update_hash_field(&mut hash, field);
        }
        for field in document.primary.iter() {
            update_hash_field(&mut hash, field);
        }
        for field in document.primary_extra.iter() {
            update_hash_field(&mut hash, field);
        }
        for field in document.secondary.iter() {
            update_hash_field(&mut hash, field);
        }
        let digest = hash.finish();
        xor_digest ^= digest;
        sum_digest = sum_digest.wrapping_add(digest.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    }
    xor_digest ^ sum_digest.rotate_left(17) ^ documents.len() as u64
}

fn request_hash(request: &Request<'_>, domain: Domain) -> u64 {
    let mut hash = Wyhash::new(0x7265_7175_6573_7421);
    update_hash_field(&mut hash, request.query.raw());
    hash.update(&[match domain {
        Domain::Skill => 0_u8,
        Domain::Mcp => 1_u8,
    }]);
    hash.update(&[match request.relevance_policy {
        RelevancePolicy::Compatible => 0_u8,
        RelevancePolicy::Intent => 1_u8,
    }]);
    if let Some(server) = request.server {
        update_hash_field(&mut hash, server);
    }
    hash.finish()
}

fn update_hash_field(hash: &mut Wyhash, field: &str) {
    let length = field.len() as u64;
    hash.update(&length.to_le_bytes());
    hash.update(field.as_bytes());
}

fn render_cursor(domain: Domain, fingerprint: u64, request_hash: u64, offset: usize) -> String {
    format!(
        "c1:{}:{fingerprint:x}:{request_hash:x}:{offset}",
        if domain == Domain::Skill { 's' } else { 'm' }
    )
}

fn parse_cursor(raw: &str) -> Result<Cursor, RetrieveError> {
    if raw.is_empty() || raw.len() > MAX_CURSOR_BYTES {
        return Err(RetrieveError::InvalidCursor);
    }
    let mut parts = raw.split(':');
    let version = parts.next().ok_or(RetrieveError::InvalidCursor)?;
    let domain_raw = parts.next().ok_or(RetrieveError::InvalidCursor)?;
    let fingerprint_raw = parts.next().ok_or(RetrieveError::InvalidCursor)?;
    let request_hash_raw = parts.next().ok_or(RetrieveError::InvalidCursor)?;
    let offset_raw = parts.next().ok_or(RetrieveError::InvalidCursor)?;
    if parts.next().is_some() || version != "c1" || domain_raw.len() != 1 {
        return Err(RetrieveError::InvalidCursor);
    }
    let domain = match domain_raw.as_bytes()[0] {
        b's' => Domain::Skill,
        b'm' => Domain::Mcp,
        _ => return Err(RetrieveError::InvalidCursor),
    };
    Ok(Cursor {
        domain,
        fingerprint: u64::from_str_radix(fingerprint_raw, 16).map_err(|_| RetrieveError::InvalidCursor)?,
        request_hash: u64::from_str_radix(request_hash_raw, 16).map_err(|_| RetrieveError::InvalidCursor)?,
        offset: offset_raw.parse::<usize>().map_err(|_| RetrieveError::InvalidCursor)?,
    })
}

struct Wyhash {
    seed: u64,
    buffer: u64,
    length: usize,
}

impl Wyhash {
    const fn new(seed: u64) -> Self {
        Self {
            seed,
            buffer: 0,
            length: 0,
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        self.length = self.length.saturating_add(bytes.len());
        let mut index = 0_usize;
        while index + 8 <= bytes.len() {
            let chunk = u64::from_le_bytes(bytes[index..index + 8].try_into().expect("8 bytes"));
            self.buffer = self.buffer.wrapping_add(wyhash_mix(chunk, self.seed));
            index += 8;
        }
        if index < bytes.len() {
            let mut tail = [0_u8; 8];
            tail[..bytes.len() - index].copy_from_slice(&bytes[index..]);
            let chunk = u64::from_le_bytes(tail);
            self.buffer = self.buffer.wrapping_add(wyhash_mix(chunk, self.seed));
        }
    }

    fn finish(self) -> u64 {
        wyhash_mix(self.buffer.wrapping_add(self.length as u64), self.seed)
    }
}

fn wyhash_mix(value: u64, seed: u64) -> u64 {
    let mut hash = value.wrapping_add(seed);
    hash ^= hash >> 32;
    hash = hash.wrapping_mul(0xd6e8_feb8_6659_fd93);
    hash ^= hash >> 32;
    hash = hash.wrapping_mul(0xd6e8_feb8_6659_fd93);
    hash ^= hash >> 32;
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepare(query: &str) -> PreparedQuery {
        PreparedQuery::prepare(query).expect("valid query")
    }

    fn request<'query>(query: &'query PreparedQuery) -> Request<'query> {
        Request {
            query,
            kind: Kind::All,
            server: None,
            limit: DEFAULT_LIMIT,
            cursor: None,
            relevance_policy: RelevancePolicy::Compatible,
        }
    }

    #[test]
    fn request_validation_rejects_invalid_source_and_cursor_states() {
        let query = prepare("monitor incidents");
        let empty = prepare("");

        request(&query).validate().expect("query alone is valid");
        Request {
            kind: Kind::Mcp,
            server: Some("datadog"),
            ..request(&empty)
        }
        .validate()
        .expect("server inventory is valid");
        assert_eq!(request(&empty).validate(), Err(ValidationError::QueryOrServerRequired));
        assert_eq!(
            Request {
                kind: Kind::Skill,
                server: Some("datadog"),
                ..request(&query)
            }
            .validate(),
            Err(ValidationError::ServerRequiresMcp)
        );
        assert_eq!(
            Request {
                limit: MAX_LIMIT + 1,
                ..request(&query)
            }
            .validate(),
            Err(ValidationError::InvalidLimit)
        );
        assert_eq!(
            Request {
                cursor: Some(""),
                ..request(&query)
            }
            .validate(),
            Err(ValidationError::InvalidCursor)
        );
        assert_eq!(
            Request {
                cursor: Some("c1:s:1:1:1"),
                ..request(&query)
            }
            .validate(),
            Err(ValidationError::CursorRequiresDomain)
        );
    }

    #[test]
    fn corpus_relevance_prefers_identities_and_rejects_one_weak_generic_hit() {
        let query = prepare("datadog monitor incidents");
        let documents = [
            Document::new(
                ["prompt-master", ""],
                "skill:prompt-master",
                ["prompt-master", "", "", ""],
                &[],
                ["Write prompts for tools", "", ""],
            ),
            Document::new(
                ["mcp_datadog_list_monitors", "list_monitors"],
                "mcp:datadog:list_monitors",
                ["datadog", "list_monitors", "mcp_datadog_list_monitors", ""],
                &[],
                ["List Datadog monitors and incidents", "", ""],
            ),
            Document::new(
                ["mcp_other_list_tools", "list_tools"],
                "mcp:other:list_tools",
                ["other", "list_tools", "mcp_other_list_tools", ""],
                &[],
                ["Return tools from a server", "", ""],
            ),
        ];
        let page = retrieve(&request(&query), Domain::Mcp, &documents).expect("retrieval succeeds");

        assert_eq!(page.total_matches, 1);
        assert_eq!(page.matches.len(), 1);
        assert_eq!(page.matches[0].document_index, 1);
    }

    #[test]
    fn relevance_rejects_isolated_generic_primary_and_short_secondary_evidence() {
        let documents = [
            Document::new(
                ["strategy-website", ""],
                "skill:strategy-website",
                ["strategy-website", "", "", ""],
                &[],
                [
                    "Website content, conversion optimization, and call-to-action guidance. Triggers on landing-page requests.",
                    "",
                    "",
                ],
            ),
            Document::new(
                ["mcp_context7_query-docs", ""],
                "mcp:context7:query-docs",
                ["context7", "query-docs", "", ""],
                &[],
                ["Call this tool on every documentation request.", "", ""],
            ),
        ];
        for raw_query in [
            "query production monitoring alerts and open incidents datadog pagerduty grafana sentry status page",
            "incident management on-call alerts",
        ] {
            let query = prepare(raw_query);
            let page = retrieve(&request(&query), Domain::Skill, &documents).expect("retrieval succeeds");
            assert_eq!(page.total_matches, 0);
            assert!(page.matches.is_empty());
        }
    }

    #[test]
    fn exact_server_identity_bypasses_the_two_hit_relevance_floor() {
        let query = prepare("datadog");
        let documents = [
            Document::new(
                ["mcp_context7_query-docs", ""],
                "mcp:context7:query-docs",
                ["context7", "query-docs", "", ""],
                &[],
                ["", "", ""],
            ),
            Document::new(
                ["mcp_datadog_list-monitors", ""],
                "mcp:datadog:list-monitors",
                ["datadog", "list-monitors", "", ""],
                &[],
                ["", "", ""],
            ),
        ];
        let page = retrieve(
            &Request {
                kind: Kind::Mcp,
                ..request(&query)
            },
            Domain::Mcp,
            &documents,
        )
        .expect("retrieval succeeds");

        assert_eq!(page.total_matches, 1);
        assert_eq!(page.matches.len(), 1);
        assert_eq!(page.matches[0].document_index, 1);
    }

    #[test]
    fn rare_short_technical_terms_remain_secondary_evidence() {
        let query = prepare("aws deployment");
        let documents: Vec<Document> = (0..RARE_SHORT_TOKEN_CATALOG_DIVISOR)
            .map(|index| {
                Document::new(
                    ["generic-helper", ""],
                    if index == 0 {
                        "skill:cloud-helper"
                    } else {
                        "skill:generic-helper"
                    },
                    [if index == 0 { "cloud-helper" } else { "generic-helper" }, "", "", ""],
                    &[],
                    [
                        if index == 0 {
                            "AWS deployment guidance"
                        } else {
                            "General workflow guidance"
                        },
                        "",
                        "",
                    ],
                )
            })
            .collect();
        let page = retrieve(
            &Request {
                kind: Kind::Skill,
                ..request(&query)
            },
            Domain::Skill,
            &documents,
        )
        .expect("retrieval succeeds");

        assert_eq!(page.total_matches, 1);
        assert_eq!(page.matches.len(), 1);
        assert_eq!(page.matches[0].document_index, 0);
    }

    #[test]
    fn intent_relevance_rejects_corpus_wide_procedural_description_terms() {
        let query = prepare("query list production monitors");
        let documents = [
            Document::new(
                ["mcp_context7_query-docs", ""],
                "mcp:context7:query-docs",
                ["context7", "query-docs", "", ""],
                &[],
                ["Query and list documentation", "", ""],
            ),
            Document::new(
                ["mcp_context7_resolve-library-id", ""],
                "mcp:context7:resolve-library-id",
                ["context7", "resolve-library-id", "", ""],
                &[],
                ["Query and list documentation", "", ""],
            ),
        ];
        let page = retrieve(
            &Request {
                kind: Kind::Mcp,
                relevance_policy: RelevancePolicy::Intent,
                ..request(&query)
            },
            Domain::Mcp,
            &documents,
        )
        .expect("retrieval succeeds");

        assert_eq!(page.total_matches, 0);
        assert!(page.matches.is_empty());
    }

    #[test]
    fn inventory_cursor_partitions_twenty_eight_tools_without_gaps() {
        let query = prepare("");
        let documents: Vec<Document> = (0..28)
            .map(|index| {
                let name = format!("mcp_datadog_tool_{index:02}");
                Document {
                    identities: [name.clone(), String::new()],
                    stable_key: name.clone(),
                    primary: ["datadog".to_owned(), name, String::new(), String::new()],
                    primary_extra: Vec::new(),
                    secondary: [String::new(), String::new(), String::new()],
                }
            })
            .collect();

        let mut seen = [false; 28];
        let mut cursor: Option<String> = None;
        let mut total_seen = 0_usize;
        loop {
            let page = retrieve(
                &Request {
                    kind: Kind::Mcp,
                    server: Some("datadog"),
                    limit: 5,
                    cursor: cursor.as_deref(),
                    ..request(&query)
                },
                Domain::Mcp,
                &documents,
            )
            .expect("retrieval succeeds");
            for matched in &page.matches {
                assert!(!seen[matched.document_index]);
                seen[matched.document_index] = true;
                total_seen = total_seen.saturating_add(1);
            }
            cursor = page.cursor_after(page.matches.len()).expect("cursor is valid");
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(total_seen, 28);
        assert!(seen.iter().all(|seen| *seen));
    }

    #[test]
    fn cursor_is_bound_to_request_and_catalog_fingerprint() {
        let query = prepare("monitor incidents");
        let changed_query = prepare("security signals");
        let documents = [
            Document::new(
                ["mcp_datadog_monitors", ""],
                "mcp:datadog:monitors",
                ["datadog", "monitors", "", ""],
                &[],
                ["Monitor incidents", "", ""],
            ),
            Document::new(
                ["mcp_datadog_incidents", ""],
                "mcp:datadog:incidents",
                ["datadog", "incidents", "", ""],
                &[],
                ["Monitor incidents", "", ""],
            ),
        ];
        let first = retrieve(
            &Request {
                kind: Kind::Mcp,
                server: Some("datadog"),
                limit: 1,
                ..request(&query)
            },
            Domain::Mcp,
            &documents,
        )
        .expect("retrieval succeeds");
        let cursor = first
            .cursor_after(first.matches.len())
            .expect("cursor is valid")
            .expect("more matches remain");

        assert_eq!(
            retrieve(
                &Request {
                    kind: Kind::Mcp,
                    server: Some("datadog"),
                    limit: 1,
                    cursor: Some(&cursor),
                    ..request(&changed_query)
                },
                Domain::Mcp,
                &documents,
            ),
            Err(RetrieveError::InvalidCursor)
        );

        let mut changed_documents = documents.to_vec();
        changed_documents[1].secondary[0] = "Changed catalog".to_owned();
        assert_eq!(
            retrieve(
                &Request {
                    kind: Kind::Mcp,
                    server: Some("datadog"),
                    limit: 1,
                    cursor: Some(&cursor),
                    ..request(&query)
                },
                Domain::Mcp,
                &changed_documents,
            ),
            Err(RetrieveError::StaleCursor)
        );
    }

    #[test]
    fn large_catalog_retrieval_remains_bounded_to_the_requested_page() {
        let query = prepare("monitor incidents");
        let documents: Vec<Document> = (0..10_000)
            .map(|index| {
                Document::new(
                    ["monitor", ""],
                    if index % 2 == 0 { "monitor-even" } else { "monitor-odd" },
                    ["datadog", "monitor", "", ""],
                    &[],
                    ["Read monitor incidents", "", ""],
                )
            })
            .collect();
        let page = retrieve(
            &Request {
                kind: Kind::Mcp,
                server: Some("datadog"),
                limit: MAX_LIMIT,
                ..request(&query)
            },
            Domain::Mcp,
            &documents,
        )
        .expect("retrieval succeeds");
        assert_eq!(page.total_matches, 10_000);
        assert_eq!(page.matches.len(), MAX_LIMIT);
        let cursor = page
            .cursor_after(page.matches.len())
            .expect("cursor is valid")
            .expect("more matches remain");
        assert!(cursor.len() <= MAX_CURSOR_BYTES);
    }

    #[test]
    fn counting_a_term_resumes_past_the_match_rather_than_inside_it() {
        assert_eq!(term_frequency("a b a", "a"), 2);
        assert_eq!(term_frequency("aa aa", "aa"), 2);
        assert_eq!(term_frequency("call add with a and b", "a"), 1);
        assert_eq!(term_frequency("banana", "a"), 0);
    }

    #[test]
    fn a_single_letter_query_token_searches_a_catalog_instead_of_spinning() {
        let query = prepare("add a b");
        let documents = [Document::new(
            ["add", "livecheck__add"],
            "livecheck__add",
            ["livecheck", "add", "livecheck__add", ""],
            &[],
            ["Add a and b", "", ""],
        )];

        let page = retrieve(&request(&query), Domain::Mcp, &documents).expect("retrieval succeeds");

        assert_eq!(page.total_matches, 1);
    }
}
