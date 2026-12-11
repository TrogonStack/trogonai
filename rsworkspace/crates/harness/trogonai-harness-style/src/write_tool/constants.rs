/// The name the model calls the tool by.
pub const WRITE_TOOL_NAME: &str = "write";

/// What the model is told the tool does.
pub(super) const DESCRIPTION: &str = "Write a whole text file in the workspace. \
Creates the file and any missing directories, and replaces the file when it already exists.";

/// The argument holding what the file will hold.
pub(super) const CONTENT_FIELD: &str = "content";

/// What the model is told `content` is.
pub(super) const CONTENT_DESCRIPTION: &str = "Everything the file will hold.";
