//! How one tool's results are cut before the dispatcher's ceiling.
//!
//! [`OutputLimit`](crate::OutputLimit) is one ceiling for every result. A tool
//! set composed in a particular style also decides, per tool, which part of a
//! long result its model sees and how the cut is announced. An [`OutputShape`]
//! is that decision. The dispatcher applies it after the tool returns and
//! before the ceiling, so a result is never longer than the ceiling whatever
//! the shape keeps, and a tool with no shape is clamped exactly as before.

use std::ops::Range;

use trogonai_harness_text::forward_boundary;
use trogonai_harness_types::ReadCoverage;

/// The shape a style gives one tool's long output.
///
/// Applied before the dispatcher's byte ceiling, so a shape chooses which end
/// of a result the model sees and the ceiling still bounds every result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputShape {
    /// Keeps the first characters and announces the rest.
    Head {
        /// The most characters kept.
        max_chars: usize,
    },
    /// Keeps the first and last characters, dropping the middle.
    ///
    /// The head keeps half of `max_chars`, rounded down, and the tail keeps
    /// the rest.
    Middle {
        /// The most characters kept, head and tail together.
        max_chars: usize,
    },
    /// Keeps the last lines that fit within both limits.
    Tail {
        /// The most lines kept.
        max_lines: usize,
        /// The most bytes kept.
        max_bytes: usize,
    },
}

impl OutputShape {
    /// A head cut at `max_chars` characters.
    #[must_use]
    pub const fn head(max_chars: usize) -> Self {
        Self::Head { max_chars }
    }

    /// A head-and-tail cut at `max_chars` characters.
    #[must_use]
    pub const fn head_and_tail(max_chars: usize) -> Self {
        Self::Middle { max_chars }
    }

    /// A tail cut at `max_lines` lines within `max_bytes` bytes.
    #[must_use]
    pub const fn tail(max_lines: usize, max_bytes: usize) -> Self {
        Self::Tail { max_lines, max_bytes }
    }

    /// `output` as this shape keeps it; output within the limits comes back
    /// unchanged.
    #[must_use]
    pub fn apply(self, output: &str) -> String {
        self.apply_clamped(output).unwrap_or_else(|| output.to_owned())
    }

    /// The shaped output, or `None` when nothing was cut.
    pub(crate) fn apply_clamped(self, output: &str) -> Option<String> {
        let dropped = self.dropped(output)?;
        let cut = Cut::new(output, dropped.clone());
        let head = output.get(..dropped.start).unwrap_or_default();
        let tail = output.get(dropped.end..).unwrap_or_default();
        Some(match self {
            Self::Head { .. } => lay_out(head, &cut.head_marker()),
            Self::Middle { .. } => format!("{head}\n{}\n{tail}", cut.middle_marker()),
            Self::Tail { .. } => format!("{}\n{tail}", cut.tail_marker()),
        })
    }

    /// The byte range this shape removes, or `None` when the output fits.
    fn dropped(self, output: &str) -> Option<Range<usize>> {
        let dropped = match self {
            Self::Head { max_chars } => head_dropped(output, max_chars),
            Self::Middle { max_chars } => middle_dropped(output, max_chars),
            Self::Tail { max_lines, max_bytes } => tail_dropped(output, max_lines, max_bytes),
        }?;
        (!dropped.is_empty()).then_some(dropped)
    }
}

/// What a cut removed, for the marker that announces it.
struct Cut {
    omitted_chars: usize,
    omitted_lines: usize,
    omitted_bytes: usize,
    resume_line: usize,
}

impl Cut {
    fn new(output: &str, dropped: Range<usize>) -> Self {
        let omitted = output.get(dropped.clone()).unwrap_or_default();
        let before = output.get(..dropped.start).unwrap_or_default();
        Self {
            omitted_chars: omitted.chars().count(),
            omitted_lines: output.get(..dropped.end).unwrap_or_default().matches('\n').count(),
            omitted_bytes: dropped.len(),
            resume_line: before.matches('\n').count() + 1,
        }
    }

    fn head_marker(&self) -> String {
        format!(
            "[{} omitted; continue at line {}]",
            counted(self.omitted_chars, "character"),
            self.resume_line
        )
    }

    fn middle_marker(&self) -> String {
        format!("[{} omitted]", counted(self.omitted_chars, "character"))
    }

    fn tail_marker(&self) -> String {
        format!(
            "[{} and {} omitted]",
            counted(self.omitted_lines, "line"),
            counted(self.omitted_bytes, "byte")
        )
    }
}

fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// The byte range a head budget drops, or `None` when the output fits.
fn head_dropped(output: &str, max_chars: usize) -> Option<Range<usize>> {
    let total = output.chars().count();
    (total > max_chars).then(|| byte_offset_of_char(output, max_chars)..output.len())
}

/// The middle byte range a head-and-tail budget drops, or `None` when the
/// output fits.
fn middle_dropped(output: &str, max_chars: usize) -> Option<Range<usize>> {
    let total = output.chars().count();
    if total <= max_chars {
        return None;
    }
    let head_chars = max_chars / 2;
    let tail_chars = max_chars - head_chars;
    Some(byte_offset_of_char(output, head_chars)..byte_offset_of_char(output, total - tail_chars))
}

fn byte_offset_of_char(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(offset, _)| offset)
}

/// The prefix a tail budget drops, or `None` when the output fits.
fn tail_dropped(output: &str, max_lines: usize, max_bytes: usize) -> Option<Range<usize>> {
    if output.split_inclusive('\n').count() <= max_lines && output.len() <= max_bytes {
        return None;
    }
    let mut start = output.len();
    let mut lines = 0;
    for line in output.split_inclusive('\n').rev() {
        let kept = output.len() - start;
        if lines == max_lines || kept + line.len() > max_bytes {
            break;
        }
        start -= line.len();
        lines += 1;
    }
    if lines == 0 && max_lines > 0 {
        start = forward_boundary(output, output.len().saturating_sub(max_bytes));
    }
    (start > 0).then_some(0..start)
}

/// The kept head with the marker on a line of its own after it.
fn lay_out(head: &str, marker: &str) -> String {
    let mut text = String::with_capacity(head.len() + marker.len() + 1);
    text.push_str(head);
    if !head.is_empty() && !head.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(marker);
    text
}

/// A read's coverage after a shape cut its result.
///
/// The model no longer saw all of it, but the digest still describes the
/// whole file, so a whole-file view becomes a hashed one. Other coverage is
/// left as it was.
pub(crate) fn narrowed_coverage(coverage: ReadCoverage) -> ReadCoverage {
    match coverage {
        ReadCoverage::FileShown => ReadCoverage::FileHashed,
        other => other,
    }
}

#[cfg(test)]
mod tests;
