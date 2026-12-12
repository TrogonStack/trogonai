/// The name the tool is called by.
#[cfg_attr(not(feature = "list"), allow(dead_code))]
pub(crate) const LIST_NAME: &str = "list_files";
/// What the model is told the tool does.
///
/// The native tool's wording, external paths included: the host lends an
/// approved directory outside the workspace to the call that named it.
#[cfg_attr(not(feature = "list"), allow(dead_code))]
pub(crate) const LIST_DESCRIPTION: &str = trogonai_harness_tool_text::LIST_FILES_DESCRIPTION;
/// The argument schema: the native tool's one optional field.
///
/// The description says the field is optional and what omitting it means. A
/// model told only that the field takes a path sends one every time.
#[cfg_attr(not(feature = "list"), allow(dead_code))]
pub(crate) const LIST_SCHEMA: &str = trogonai_harness_tool_text::LIST_FILES_SCHEMA;
/// How many entries the host is asked for.
///
/// The native tool acquires at most this many raw entries and says the scan
/// was limited when there were more.
#[cfg_attr(not(feature = "list"), allow(dead_code))]
pub(crate) const LIST_MAX_RAW_ENTRIES: u32 = 200;
/// A root the listing heading is measured from and nothing is read from.
///
/// The guest is lent a workspace by id and never learns where it is, so the
/// heading is the requested path relative to a stand-in root.
pub(crate) const LIST_SHOWN_ROOT: &str = "/workspace";
/// The name the tool is called by.
pub(crate) const READ_NAME: &str = "read_file";
/// What the model is told the tool does.
///
/// The native tool's wording, external paths included: the host lends an
/// approved path outside the workspace to the call that named it.
#[cfg_attr(feature = "list", allow(dead_code))]
pub(crate) const READ_DESCRIPTION: &str = trogonai_harness_tool_text::READ_FILE_DESCRIPTION;
/// The argument schema, with the native tool's fields in the native order.
#[cfg_attr(feature = "list", allow(dead_code))]
pub(crate) const READ_SCHEMA: &str = trogonai_harness_tool_text::READ_FILE_SCHEMA;
/// The largest snapshot a read takes of one file.
///
/// The snapshot is what the freshness digest is taken over, so it is sized for
/// "is this still the file the model read" rather than for what the model gets
/// to see. Past it the digest describes a prefix and the read says so.
#[cfg_attr(feature = "list", allow(dead_code))]
pub(crate) const READ_MAX_SNAPSHOT_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Bytes of a result held back for what surrounds the rendered lines: the path
/// and content tags and one truncation notice.
pub(crate) const READ_ENVELOPE_RESERVE: usize = 256;
pub(crate) const READ_FAILURE_SUGGESTION: &str =
    "Run glob_files to discover matching paths, or check the path relative to the workspace.";
pub(crate) const READ_REGULAR_FILE_SUGGESTION: &str =
    "Use glob_files to inspect directory contents, then choose a regular file.";

/// How many `read_file` or `list_files` calls of one step may run at once.
///
/// Each call gets a store of its own and only reads, so calls cannot see each
/// other; the bound matches the host's default read-group capacity.
pub(crate) const READ_GROUP_CAPACITY: u32 = 8;
