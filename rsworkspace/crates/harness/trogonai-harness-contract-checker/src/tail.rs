//! What a check printed, cut to what the model should read.
//!
//! A failing test suite says why near the end, after pages of progress lines,
//! so the report keeps the tail. Runs of one repeated line are collapsed first,
//! because a loop that printed the same warning ten thousand times would
//! otherwise be the whole tail.

use std::collections::VecDeque;

use crate::constants::{KEPT_BYTES, KEPT_LINES};

/// A rolling window over a check's combined output.
#[derive(Debug, Default)]
pub struct Tail {
    bytes: VecDeque<u8>,
    dropped: bool,
}

impl Tail {
    /// Adds what the check just printed, forgetting the oldest bytes past
    /// [`KEPT_BYTES`].
    pub fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend(chunk);
        let excess = self.bytes.len().saturating_sub(KEPT_BYTES);
        if excess > 0 {
            self.bytes.drain(..excess);
            self.dropped = true;
        }
    }

    /// The report text: repeated lines collapsed, the last [`KEPT_LINES`] kept.
    pub fn finish(self) -> String {
        let bytes: Vec<u8> = self.bytes.into_iter().collect();
        let text = String::from_utf8_lossy(&bytes);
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
        let cut = self.dropped || lines.len() > KEPT_LINES;
        let kept = lines.split_off(lines.len().saturating_sub(KEPT_LINES));
        let mut report = String::new();
        if cut {
            report.push_str("[earlier output omitted]\n");
        }
        report.push_str(&kept.join("\n"));
        report
    }
}

fn flush_repeats(lines: &mut Vec<String>, repeats: &mut usize) {
    if *repeats > 0 {
        lines.push(format!("[previous line repeated {repeats} more times]"));
        *repeats = 0;
    }
}

#[cfg(test)]
mod tests;
