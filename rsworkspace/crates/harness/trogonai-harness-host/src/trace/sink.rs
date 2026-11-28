//! Where an assembled trace line goes.

use std::sync::Mutex;

/// A destination for finished trace lines.
///
/// Deliberately synchronous. An implementation that must not block should buffer.
pub trait TraceSink: Send + Sync {
    /// Records one line, which already ends in a newline.
    ///
    /// A sink cannot fail in a way its caller could act on: the caller is a
    /// trace statement. An implementation that cannot write drops the line.
    fn write_line(&self, line: &str);
}

/// The standard error stream, which is what `TROGONAI_AGENT_TRACE_STDERR` asks for.
#[derive(Debug, Clone, Copy, Default)]
pub struct StderrTraceSink;

impl TraceSink for StderrTraceSink {
    fn write_line(&self, line: &str) {
        eprint!("{line}");
    }
}

/// A destination that keeps its lines in memory.
///
/// For tests, and for an embedder that wants the trace without a file: the
/// reference can only be tested by writing to a temporary directory and reading
/// it back, which is why its own tests assert with substring searches.
#[derive(Debug, Default)]
pub struct CapturingTraceSink {
    lines: Mutex<Vec<String>>,
}

impl CapturingTraceSink {
    /// A sink holding nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every line written so far, in order, newlines included.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.lines
            .lock()
            .expect("a trace sink's lines outlive any panic that could poison them")
            .clone()
    }

    /// Everything written so far, concatenated.
    #[must_use]
    pub fn written(&self) -> String {
        self.lines().concat()
    }
}

impl TraceSink for CapturingTraceSink {
    fn write_line(&self, line: &str) {
        self.lines
            .lock()
            .expect("a trace sink's lines outlive any panic that could poison them")
            .push(line.to_owned());
    }
}

/// When a trace log has grown enough to be started over.
///
/// The policy is a value here so a host that appends to the file does not have to carry the
/// number that decides when not to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogRotation {
    max_bytes: u64,
}

impl LogRotation {
    /// The default two-mebibyte trace-file ceiling.
    pub const DEFAULT_MAX_BYTES: u64 = 2 * 1024 * 1024;

    /// A policy with a ceiling of `max_bytes`.
    #[must_use]
    pub const fn new(max_bytes: u64) -> Self {
        Self { max_bytes }
    }

    /// The ceiling this policy applies.
    #[must_use]
    pub const fn max_bytes(self) -> u64 {
        self.max_bytes
    }

    /// Whether a log of this size should be started over rather than appended to.
    #[must_use]
    pub const fn should_rotate(self, size_bytes: u64) -> bool {
        size_bytes > self.max_bytes
    }
}

impl Default for LogRotation {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MAX_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capturing_sink_keeps_the_lines_it_was_given_in_order() {
        let sink = CapturingTraceSink::new();
        sink.write_line("first\n");
        sink.write_line("second\n");
        assert_eq!(sink.lines(), vec!["first\n".to_owned(), "second\n".to_owned()]);
        assert_eq!(sink.written(), "first\nsecond\n");
    }

    #[test]
    fn a_log_exactly_at_the_ceiling_is_still_appended_to() {
        let rotation = LogRotation::default();
        assert_eq!(rotation.max_bytes(), 2 * 1024 * 1024);
        assert!(!rotation.should_rotate(rotation.max_bytes()));
        assert!(rotation.should_rotate(rotation.max_bytes() + 1));
    }
}
