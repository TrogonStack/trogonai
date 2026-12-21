//! Labels and local-time headers for full-transcript entries.

use std::io::{Cursor, Write};

use trogonai_harness_types::local_time::LocalReading;

/// What kind of full-transcript entry a header is naming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A user prompt.
    Prompt,
    /// A model response.
    Response,
    /// A tool call or result.
    Tool,
    /// A subagent / task turn.
    Task,
    /// An issue raised to the person.
    Issue,
    /// A non-error notice.
    Notice,
    /// An error notice.
    ErrorNotice,
    /// A usage / billing line.
    Usage,
}

impl Kind {
    /// The label written into a header for this kind.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Prompt => "Prompt",
            Self::Response => "Response",
            Self::Tool => "Tool",
            Self::Task => "Task",
            Self::Issue => "Issue",
            Self::Notice => "Notice",
            Self::ErrorNotice => "Error",
            Self::Usage => "Usage",
        }
    }
}

/// Formats an entry header in the local time zone into `buf`, or `None` when the
/// timestamp is out of range.
///
/// The buffer must be large enough for the longest header (~48 bytes).
#[must_use]
pub fn format_header(buf: &mut [u8], timestamp_ms: i64, kind: Kind) -> Option<&str> {
    if timestamp_ms <= 0 {
        return None;
    }
    let reading = LocalReading::at(timestamp_ms)?;
    let mut cursor = Cursor::new(&mut *buf);
    write!(cursor, "{reading} · {}", kind.label()).ok()?;
    let len = cursor.position() as usize;
    std::str::from_utf8(&buf[..len]).ok()
}

#[cfg(test)]
mod tests;
