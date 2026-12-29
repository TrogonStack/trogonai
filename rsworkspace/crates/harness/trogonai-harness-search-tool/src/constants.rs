#[cfg(not(any(feature = "glob", feature = "candidates")))]
pub(crate) const NAME: &str = "grep_files";
#[cfg(feature = "glob")]
pub(crate) const NAME: &str = "glob_files";

/// What a client shows while a call runs, followed by the call's `pattern`.
#[cfg(not(any(feature = "glob", feature = "candidates")))]
pub(crate) const ACTION_LABEL: &str = "Searching for";
#[cfg(feature = "glob")]
pub(crate) const ACTION_LABEL: &str = "Finding";

/// What a client shows once a call is done, followed by the call's `pattern`.
#[cfg(not(any(feature = "glob", feature = "candidates")))]
pub(crate) const COMPLETED_ACTION_LABEL: &str = "Searched for";
#[cfg(feature = "glob")]
pub(crate) const COMPLETED_ACTION_LABEL: &str = "Found";

#[cfg(not(any(feature = "glob", feature = "candidates")))]
pub(crate) const DESCRIPTION: &str = concat!(
    "Search file contents for a regular expression, as rg does (a|b finds either; a pattern that does not compile is searched as the text it spells), or for literal text when regex is false; use it instead of grep or rg in shell. A truncated result returns a cursor for the next page. ",
    trogonai_harness_tool_text::external_paths!(),
);
#[cfg(feature = "glob")]
pub(crate) const DESCRIPTION: &str = trogonai_harness_tool_text::GLOB_FILES_DESCRIPTION;

#[cfg(not(any(feature = "glob", feature = "candidates")))]
pub(crate) const SCHEMA: &str = concat!(
    r#"{"type":"object","properties":{"#,
    r#""pattern":{"type":"string","description":"Regex, or literal text when regex is false."},"#,
    r#""path":{"type":"string","minLength":1,"description":"Search root; omit it for the current directory, never send an empty string."},"#,
    r#""include":{"type":"string","description":"Path glob, such as src/**/*.ts."},"#,
    r#""case_insensitive":{"type":"boolean"},"#,
    r#""regex":{"type":"boolean","description":"false for literal text; default true."},"#,
    r#""mode":{"type":"string","enum":["matches","files_with_matches","count"],"description":"lines, file paths, or per-file counts."},"#,
    r#""head_limit":{"type":"integer"},"#,
    r#""offset":{"type":"integer","description":"Zero-based; not with cursor."},"#,
    r#""context_lines":{"type":"integer"},"#,
    r#""cursor":{"type":"string","description":"From a truncated page; not with offset."}"#,
    r#"},"required":["pattern"]}"#
);
#[cfg(feature = "glob")]
pub(crate) const SCHEMA: &str = trogonai_harness_tool_text::GLOB_FILES_SCHEMA;

pub(crate) const MAX_CANDIDATE_INPUT_BYTES: usize = 64 * 1024;
pub(crate) const CANDIDATES: bool = cfg!(all(feature = "candidates", not(feature = "glob")));

#[cfg(all(feature = "candidates", not(feature = "glob")))]
pub(crate) use candidates::*;

#[cfg(all(feature = "candidates", not(feature = "glob")))]
mod candidates {
    pub(crate) const NAME: &str = "candidate_files";
    pub(crate) const ACTION_LABEL: &str = "Listing files under";
    pub(crate) const COMPLETED_ACTION_LABEL: &str = "Listed files under";
    pub(crate) const DESCRIPTION: &str = "List candidate file paths without reading file contents. Pass the returned cursor to continue the same search. An incomplete page means the host may have skipped paths.";
    pub(crate) const SCHEMA: &str = concat!(
        r#"{"type":"object","additionalProperties":false,"properties":{"#,
        r#""path":{"type":"string","minLength":1,"description":"Admitted root. Omit for the workspace."},"#,
        r#""include":{"type":"string","minLength":1,"description":"Path glob relative to the search root."},"#,
        r#""head_limit":{"type":"integer","minimum":1,"maximum":100,"default":100},"#,
        r#""cursor":{"type":"string","minLength":1,"description":"From a previous page with the same root and filter."}}}"#
    );
}

/// A grep page, a candidate page, and every glob listing.
pub(crate) const DEFAULT_ENTRIES: u32 = 100;
#[cfg(not(feature = "glob"))]
pub(crate) const MAX_ENTRIES: u32 = 100;
#[cfg(not(feature = "glob"))]
pub(crate) const MAX_CONTEXT_LINES: u64 = 5;
pub(crate) const FOOTER_RESERVE_BYTES: u64 = 512;

/// What a glob says when the host stopped at a limit or skipped content. The
/// host does not say which, so this stands for the native discovery notes.
#[cfg(feature = "glob")]
pub(crate) const GLOB_INCOMPLETE_NOTE: &str =
    "... discovery may be incomplete; the search stopped at a host limit or skipped content\n";

#[cfg(not(feature = "glob"))]
pub(crate) const INCOMPLETE_NOTE: &str =
    "... results may be incomplete; the search stopped at a host limit or skipped content\n";
