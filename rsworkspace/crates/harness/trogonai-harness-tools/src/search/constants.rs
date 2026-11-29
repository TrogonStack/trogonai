pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

pub(super) const SEMANTIC_SEARCH_DESCRIPTION: &str = "Lexically search workspace files for concept keywords when exact symbols are unknown, ranking likely files for follow-up reads. This is not embedding or true semantic search. When to use: explore unfamiliar concepts, features, or responsibilities. When NOT to use: exact symbols, literal text, file names, counts, or narrow known-path inspection.";

pub(super) const QUERY_DESCRIPTION: &str = "Natural-language search query describing what you are looking for.";

pub(super) const PATH_DESCRIPTION: &str =
    "Optional search root relative to the workspace. Defaults to current directory.";

/// How many files a search will look at before it gives up on the rest.
///
/// Every candidate is read in full, so an unbounded walk of a large tree is an unbounded number
/// of file reads before the model gets its first word back.
pub(super) const WALK_ENTRY_CAP: usize = 2000;

/// The largest file a search will read.
///
/// A file over the ceiling is skipped rather than scored on its first half: a partial score
/// ranks a file against others that were read whole, which is a worse answer than leaving it
/// out.
pub(super) const SCANNED_FILE_CAP: usize = 100 * 1024;

/// How many keywords a query is cut into.
///
/// A query is read left to right and stops here, so a long sentence is searched by its opening.
pub(super) const MAX_KEYWORDS: usize = 16;

/// The shortest run of characters that counts as a keyword.
pub(super) const MIN_KEYWORD_BYTES: usize = 2;

/// What a keyword in a file's own name is worth.
///
/// A name is one line's worth of text that describes the whole file, so a match in it says more
/// about the file than a match in any single line of it does.
pub(super) const BASENAME_SCORE: u32 = 3;

/// Words carried by every question, which no file is more likely to answer for.
pub(super) const STOP_WORDS: &[&str] = &[
    "a", "an", "the", "is", "are", "was", "were", "in", "on", "at", "to", "for", "of", "and", "or", "not", "it",
    "this", "that", "with", "from", "by", "as", "do", "does", "how", "what", "where", "when", "why", "which",
];
