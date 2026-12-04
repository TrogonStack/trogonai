pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

pub(super) const TOOL: &str = "web_fetch";

/// What stands in for a body that must not reach a model.
///
/// One string rather than two, because the failure preview and the converted
/// content say the same thing about the same bytes.
pub const BINARY_BODY_PLACEHOLDER: &str = "binary or non-utf8 response omitted";

/// How much of a failing response is quoted back to the model.
///
/// Enough to recognize an error page, not enough for the body of a failed fetch
/// to become the turn.
pub const MAX_FAILURE_BODY_PREVIEW_BYTES: usize = 4096;
