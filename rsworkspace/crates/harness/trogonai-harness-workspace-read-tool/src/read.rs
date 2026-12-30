//! What `read_file` is asked and what it answers, apart from how the bytes are
//! acquired.
//!
//! Kept free of the generated bindings so it is tested without a host.

use serde::Deserialize;
use trogonai_harness_contracts::{Detail, ExecutionFailure};
use trogonai_harness_text::excerpt::{LineWindow, ReadLimits};
use trogonai_harness_text::read_view::MAX_ATTACH_IMAGE_BYTES;
use trogonai_harness_types::ToolName;

use crate::constants;

#[derive(Debug, Deserialize)]
struct Arguments {
    path: String,
    #[serde(default)]
    start_line: Option<usize>,
    #[serde(default)]
    line_count: Option<usize>,
}

/// One call, decoded.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Request {
    /// The path as the model sent it, less surrounding whitespace.
    pub(crate) path: String,
    /// The lines asked for.
    pub(crate) window: LineWindow,
    /// Whether the call named no window at all.
    pub(crate) full_view: bool,
}

/// Why a call was not decoded.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The arguments are not the document the schema describes. The host
    /// reports this as an invalid request, as it does for every tool.
    Malformed(String),
    /// The arguments are well formed and ask for something that cannot be
    /// read. The body is what the model corrects its next call from.
    Answered(String),
}

impl Request {
    /// Decodes the arguments, or says why they describe no read.
    pub(crate) fn decode(input_json: &str) -> Result<Self, Refused> {
        let arguments: Arguments =
            serde_json::from_str(input_json).map_err(|error| Refused::Malformed(error.to_string()))?;
        let full_view = arguments.start_line.is_none() && arguments.line_count.is_none();
        let window = LineWindow::new(arguments.start_line, arguments.line_count)
            .map_err(|error| Refused::Answered(error.to_string()))?;
        // Models routinely quote a path with a stray newline or leading space
        // from whatever listing they read it out of. Trimming exactly the four
        // ASCII space characters, rather than every Unicode space, keeps a file
        // whose name really does end in a non-breaking space reachable.
        let path = arguments
            .path
            .trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n'));
        if path.is_empty() {
            return Err(Refused::Answered(failure("InvalidPath", path)));
        }
        Ok(Self {
            path: path.to_owned(),
            window,
            full_view,
        })
    }

    /// The path the model is told it read.
    pub(crate) fn display_path(&self) -> String {
        crate::shown::shown(&self.path)
    }
}

/// The bounds one result is rendered within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Budget {
    /// The bounds on the rendered text.
    pub(crate) limits: ReadLimits,
    /// The largest image, in raw bytes, that may be attached.
    pub(crate) image_bytes: usize,
}

impl Budget {
    /// Fits a result inside what the invocation allows.
    ///
    /// The host refuses a result over the invocation's ceiling outright, where
    /// a native dispatcher would clip it, so the clipping has to happen here.
    pub(crate) fn within(max_result_bytes: u64, display_path: &str) -> Self {
        let ceiling = usize::try_from(max_result_bytes).unwrap_or(usize::MAX);
        let room = ceiling.saturating_sub(display_path.len() + constants::READ_ENVELOPE_RESERVE);
        Self {
            limits: ReadLimits {
                max_output_bytes: ReadLimits::DEFAULT.max_output_bytes.min(room),
                ..ReadLimits::DEFAULT
            },
            image_bytes: MAX_ATTACH_IMAGE_BYTES.min(room),
        }
    }
}

const fn tool_name() -> ToolName {
    ToolName::from_static(constants::READ_NAME)
}

/// The body a failed read sends the model.
///
/// Structured rather than a sentence, because the model's next move is to name
/// a path again and the fields say which path was refused and which field
/// carried it.
pub(crate) fn failure(error: &str, path: &str) -> String {
    ExecutionFailure::new(tool_name(), "read_file failed")
        .with_detail(Detail::text("field", "path"))
        .with_detail(Detail::text("path", path))
        .with_detail(Detail::text("error", error))
        .suggesting(constants::READ_FAILURE_SUGGESTION)
        .to_json()
}

/// The body a read sends when the operating system refused a read the host
/// admitted: the native tool's words, so the model is told the OS, not the
/// permission policy, is what denied it.
pub(crate) fn access_denied(path: &str) -> String {
    ExecutionFailure::access_denied(tool_name(), std::path::Path::new(path), "AccessDenied").to_json()
}

/// The body a read sends when the target is not a regular file.
pub(crate) fn not_a_regular_file(path: &str) -> String {
    ExecutionFailure::new(tool_name(), "read_file requires a regular file")
        .with_detail(Detail::text("field", "path"))
        .with_detail(Detail::text("path", path))
        .with_detail(Detail::text("error", "NotRegularFile"))
        .suggesting(constants::READ_REGULAR_FILE_SUGGESTION)
        .to_json()
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
