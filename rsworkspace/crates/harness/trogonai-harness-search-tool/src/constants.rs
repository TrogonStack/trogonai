#[cfg(not(feature = "glob"))]
pub(crate) const NAME: &str = "grep_files";
#[cfg(feature = "glob")]
pub(crate) const NAME: &str = "glob_files";

#[cfg(not(feature = "glob"))]
pub(crate) const DESCRIPTION: &str = concat!(
    "Search file contents for a regular expression, as rg does (a|b finds either; a pattern that does not compile is searched as the text it spells), or for literal text when regex is false; use it instead of grep or rg in shell. Narrow with path and include, and choose mode: matches for lines, files_with_matches for paths, or count. A truncated result returns a cursor to pass back for the next page. ",
    trogonai_harness_tool_text::external_paths!(),
);
#[cfg(feature = "glob")]
pub(crate) const DESCRIPTION: &str = trogonai_harness_tool_text::GLOB_FILES_DESCRIPTION;

#[cfg(not(feature = "glob"))]
pub(crate) const SCHEMA: &str = concat!(
    r#"{"type":"object","properties":{"#,
    r#""pattern":{"type":"string","description":"A regular expression, or literal text when regex is false."},"#,
    r#""path":{"type":"string","minLength":1,"description":"Search root; omit it for the current directory, never send an empty string."},"#,
    r#""include":{"type":"string","description":"Glob on file paths, such as src/**/*.ts."},"#,
    r#""case_insensitive":{"type":"boolean","description":"Match case-insensitively."},"#,
    r#""regex":{"type":"boolean","description":"false searches pattern as literal text; omitted or true, as a regular expression."},"#,
    r#""mode":{"type":"string","enum":["matches","files_with_matches","count"],"description":"matching lines, matching file paths, or per-file match counts."},"#,
    r#""head_limit":{"type":"integer","description":"Most results to return."},"#,
    r#""offset":{"type":"integer","description":"Zero-based result offset; not with cursor."},"#,
    r#""context_lines":{"type":"integer","description":"Lines of context around each match."},"#,
    r#""cursor":{"type":"string","description":"Cursor from a truncated page; not with offset."}"#,
    r#"},"required":["pattern"]}"#
);
#[cfg(feature = "glob")]
pub(crate) const SCHEMA: &str = trogonai_harness_tool_text::GLOB_FILES_SCHEMA;

/// A grep page, and every glob listing: the native tools show this many.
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
