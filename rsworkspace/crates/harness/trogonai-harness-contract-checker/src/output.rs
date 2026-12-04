//! What a check printed, cut to what the model should read.
//!
//! A failing check usually says why at both ends: the first error a compiler
//! hit, and the summary a test suite prints last, with pages of progress lines
//! between them. So the report keeps how the output began and how it ended,
//! and says how much of the middle it dropped. Runs of one repeated line are
//! collapsed first, because a loop that printed the same warning ten thousand
//! times would otherwise be the whole report.

use trogonai_harness_text::HeadTailBuffer;

use crate::constants::{KEPT_BYTES, KEPT_HEAD_LINES, KEPT_LINES};

/// A check's combined output, bounded to its first and latest bytes.
#[derive(Debug)]
pub struct CheckOutput {
    kept: HeadTailBuffer,
}

impl Default for CheckOutput {
    fn default() -> Self {
        Self {
            kept: HeadTailBuffer::new(KEPT_BYTES),
        }
    }
}

impl CheckOutput {
    /// Adds what the check just printed. Past [`KEPT_BYTES`] the middle is
    /// forgotten and counted.
    pub fn push(&mut self, chunk: &[u8]) {
        self.kept.push(chunk);
    }

    /// The report text: repeated lines collapsed, at most [`KEPT_LINES`] kept
    /// from the two ends, and a line where anything was dropped saying how
    /// much.
    pub fn finish(self) -> String {
        let parts = self.kept.parts().line_safe();
        let mut lines = collapse(&parts.head);
        let gap = (parts.omitted_bytes > 0).then_some(lines.len());
        lines.extend(collapse(&parts.tail));

        let (head, tail) = match gap {
            None if lines.len() <= KEPT_LINES => (lines.len(), 0),
            None => (KEPT_HEAD_LINES, KEPT_LINES - KEPT_HEAD_LINES),
            Some(gap) => {
                let tail = (lines.len() - gap).min(KEPT_LINES - gap.min(KEPT_HEAD_LINES));
                (gap.min(KEPT_LINES - tail), tail)
            }
        };
        let omitted_lines = lines.len() - head - tail;
        let mut report: Vec<String> = lines.drain(..head).collect();
        if let Some(marker) = omission(omitted_lines, parts.omitted_bytes) {
            report.push(marker);
        }
        report.extend(lines.drain(lines.len() - tail..));
        report.join("\n")
    }
}

/// The lines of `text`, with each run of one repeated line collapsed into the
/// line and a count.
fn collapse(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut repeats = 0_usize;
    for line in text.lines() {
        let line = line.trim_end();
        if lines.last().is_some_and(|last| last == line) {
            repeats += 1;
            continue;
        }
        flush_repeats(&mut lines, &mut repeats);
        lines.push(line.to_owned());
    }
    flush_repeats(&mut lines, &mut repeats);
    lines
}

fn flush_repeats(lines: &mut Vec<String>, repeats: &mut usize) {
    if *repeats > 0 {
        lines.push(format!("[previous line repeated {repeats} more times]"));
        *repeats = 0;
    }
}

/// The line that stands where output was dropped, naming how much, or none
/// when nothing was.
fn omission(lines: usize, bytes: usize) -> Option<String> {
    match (lines, bytes) {
        (0, 0) => None,
        (lines, 0) => Some(format!("[... {lines} lines omitted ...]")),
        (0, bytes) => Some(format!("[... {bytes} bytes omitted ...]")),
        (lines, bytes) => Some(format!("[... {lines} lines and {bytes} more bytes omitted ...]")),
    }
}

#[cfg(test)]
mod tests;
