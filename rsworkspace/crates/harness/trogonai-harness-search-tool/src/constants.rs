#[cfg(not(feature = "glob"))]
pub(crate) const NAME: &str = "grep_files";
#[cfg(feature = "glob")]
pub(crate) const NAME: &str = "glob_files";

#[cfg(not(feature = "glob"))]
pub(crate) const DESCRIPTION: &str = concat!(
    "Search file contents for a regular expression, as rg does (a|b finds either; a pattern that does not compile is searched as the text it spells), or for literal text when regex is false; use it instead of grep or rg in shell. A truncated result returns a cursor for the next page. ",
    trogonai_harness_tool_text::external_paths!(),
);
#[cfg(feature = "glob")]
pub(crate) const DESCRIPTION: &str = trogonai_harness_tool_text::GLOB_FILES_DESCRIPTION;

#[cfg(not(feature = "glob"))]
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

/// A grep page, and every glob listing: the native tools show this many.
pub(crate) const DEFAULT_ENTRIES: u32 = 100;
#[cfg(not(feature = "glob"))]
pub(crate) const MAX_ENTRIES: u32 = 100;
#[cfg(not(feature = "glob"))]
pub(crate) const MAX_CONTEXT_LINES: u64 = 5;
pub(crate) const FOOTER_RESERVE_BYTES: u64 = 512;

/// How many `grep_files` or `glob_files` calls of one step may run at once.
///
/// Each call gets a store of its own, walks the workspace on a blocking
/// thread of its own and only reads, so calls cannot see each other. The bound
/// is the host's default read-group capacity. Over a real repository (#2558),
/// 8 greps in one group finished 5x sooner and 8 globs 7x sooner for about the
/// same CPU. The host also admits only as many searches at once as the
/// process's open-file limit has room for (#2561).
pub(crate) const SEARCH_GROUP_CAPACITY: u32 = 8;

/// What a glob says when the host stopped at a limit or skipped content. The
/// host does not say which, so this stands for the native discovery notes.
#[cfg(feature = "glob")]
pub(crate) const GLOB_INCOMPLETE_NOTE: &str =
    "... discovery may be incomplete; the search stopped at a host limit or skipped content\n";

#[cfg(not(feature = "glob"))]
pub(crate) const INCOMPLETE_NOTE: &str =
    "... results may be incomplete; the search stopped at a host limit or skipped content\n";
