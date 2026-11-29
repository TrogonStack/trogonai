#[cfg(not(feature = "glob"))]
pub(crate) const NAME: &str = "grep_files";
#[cfg(feature = "glob")]
pub(crate) const NAME: &str = "glob_files";

#[cfg(not(feature = "glob"))]
pub(crate) const DESCRIPTION: &str = concat!(
    "Search text files for a literal substring or, with regex, a regular expression, optionally narrowed by path/include, with output modes for matching lines, files-with-matches, or counts plus head_limit/offset pagination and bounded context_lines for matches mode. ",
    trogonai_harness_tool_text::external_paths!(),
    " Use include as the type/path filter, such as *.zig. When to use: find exact symbols, strings, TODOs, or usage sites. When NOT to use: avoid unknown-concept exploration, filename lookup, known-path reads, and shell grep; do not repeat the same or equivalent search after a caller search only finds a definition."
);
#[cfg(feature = "glob")]
pub(crate) const DESCRIPTION: &str = trogonai_harness_tool_text::GLOB_FILES_DESCRIPTION;

#[cfg(not(feature = "glob"))]
pub(crate) const SCHEMA: &str = concat!(
    r#"{"type":"object","properties":{"#,
    r#""pattern":{"type":"string","description":"Literal plain-text pattern to search for, or a regular expression when regex is true."},"#,
    r#""path":{"type":"string","minLength":1,"description":"Optional search root relative to the workspace root, or an external path using an absolute path, ~/..., or a relative workspace escape such as ../...; external access is subject to permission policy. Omit this field to use the current directory; never send an empty string. Narrow it when possible."},"#,
    r#""include":{"type":"string","description":"Optional glob pattern applied to candidate file paths before reading files, such as *.zig or src/**/*.ts."},"#,
    r#""case_insensitive":{"type":"boolean","description":"Search case-insensitively when true."},"#,
    r#""regex":{"type":"boolean","description":"Treat pattern as a regular expression when true."},"#,
    r#""mode":{"type":"string","enum":["matches","files_with_matches","count"],"description":"Use matches for line matches, files_with_matches for unique matching paths, or count for matching-line and matching-file counts, qualified when coverage is incomplete."},"#,
    r#""head_limit":{"type":"integer","description":"Optional positive maximum results to return for matches or files_with_matches. Defaults to the normal output cap."},"#,
    r#""offset":{"type":"integer","description":"Optional zero-based result offset for matches or files_with_matches pagination. Defaults to 0. Not allowed together with cursor."},"#,
    r#""context_lines":{"type":"integer","description":"Optional non-negative number of lines before and after each emitted match in matches mode. Bounded by the tool."},"#,
    r#""cursor":{"type":"string","description":"The cursor a truncated page returned, to read the next page of the same search. Not allowed together with offset."}"#,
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
