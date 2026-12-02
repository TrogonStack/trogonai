//! What a managed run has written since its output was last delivered.
//!
//! The allowance bounds memory, not the run: past it, the beginning and the
//! latest output are kept, the middle is dropped and counted, and the command
//! goes on. What a command prints last is usually what decides the call, so a
//! buffer that kept only the beginning would drop exactly that.

use std::collections::VecDeque;

use trogonai_harness_text::{utf8_prefix_end, utf8_suffix_start};

use super::constants::RETAINED_HEAD_SHARE;
use crate::stream_preview::truncation_line;

/// Output held for the next delivery: a head, a sliding tail, and a count of
/// what fell between them.
#[derive(Debug)]
pub(super) struct RetainedOutput {
    limit: usize,
    /// The first bytes since the last delivery, and everything a pending
    /// delivery was shown, which must stay byte for byte until it commits.
    head: Vec<u8>,
    /// The delivery shown and not yet taken, if any.
    shown: Option<Shown>,
    /// The latest bytes, at most the tail's share of the allowance.
    tail: VecDeque<u8>,
    /// Bytes dropped between the head and the tail.
    omitted: usize,
}

/// A delivery's place in the head, and what to undo if it is never taken.
#[derive(Debug, Clone, Copy)]
struct Shown {
    /// How much of the head it was shown.
    len: usize,
    /// Where the head ended before the delivery was laid out.
    head_end: usize,
    /// Where the bytes laid out from the tail start, after any marker line.
    tail_start: usize,
    /// The bytes the marker line counted.
    omitted: usize,
}

impl RetainedOutput {
    pub(super) const fn new(limit: usize) -> Self {
        Self {
            limit,
            head: Vec::new(),
            shown: None,
            tail: VecDeque::new(),
            omitted: 0,
        }
    }

    const fn head_limit(&self) -> usize {
        self.limit / RETAINED_HEAD_SHARE
    }

    /// What the tail may hold: the rest of the allowance, including any part of
    /// the head's share a character cut short gave back.
    fn tail_limit(&self) -> usize {
        self.limit - self.head.len().min(self.head_limit())
    }

    /// Whether bytes have been dropped since the last delivery.
    pub(super) const fn is_clipped(&self) -> bool {
        self.omitted > 0
    }

    /// Takes the next bytes the run wrote, and says whether any were dropped.
    pub(super) fn append(&mut self, mut chunk: &[u8]) -> bool {
        if self.tail.is_empty() && self.omitted == 0 {
            let take = self.head_limit().saturating_sub(self.head.len()).min(chunk.len());
            self.head.extend_from_slice(&chunk[..take]);
            chunk = &chunk[take..];
            if chunk.is_empty() {
                return false;
            }
            // The head is closing: a character it cut short moves to the tail,
            // where the rest of it follows, unless a delivery already showed
            // its start, in which case everything gathered for it stays.
            let complete = utf8_prefix_end(&self.head);
            let keep = if self.shown() > complete {
                self.head.len()
            } else {
                complete
            };
            self.tail.extend(self.head.drain(keep..));
            // A delivery already showed the start of that character, so it
            // stays in the head, and the bytes that finish it join it there
            // rather than in a tail the middle may be cut from.
            while utf8_prefix_end(&self.head) < self.head.len()
                && let Some((&byte, rest)) = chunk.split_first()
                && (0x80..=0xBF).contains(&byte)
            {
                self.head.push(byte);
                chunk = rest;
            }
            if chunk.is_empty() {
                return false;
            }
        }
        // Only the last bytes that fit are copied, so a large chunk costs no
        // more memory than the allowance.
        let room = self.tail_limit();
        let skipped = chunk.len().saturating_sub(room);
        let chunk = &chunk[skipped..];
        let overflow = (self.tail.len() + chunk.len()).saturating_sub(room);
        self.tail.drain(..overflow);
        self.tail.extend(chunk);
        self.omitted += skipped + overflow;
        skipped + overflow > 0
    }

    /// The bytes a delivery shows: everything held, with a line where the
    /// middle was dropped saying how much of it there was.
    ///
    /// What is returned stays in place, unchanged, until [`Self::delivered`]
    /// takes it or [`Self::withdraw`] puts it back: later output is added after
    /// it and never cuts into it, and asking again meanwhile returns it as it
    /// was.
    pub(super) fn pending(&mut self) -> &[u8] {
        if let Some(shown) = self.shown {
            return &self.head[..shown.len];
        }
        let head_end = self.head.len();
        let mut omitted = 0;
        if self.omitted > 0 {
            let partial = utf8_suffix_start(self.tail.make_contiguous());
            self.tail.drain(..partial);
            omitted = std::mem::take(&mut self.omitted) + partial;
            if self.head.last().is_some_and(|byte| *byte != b'\n') {
                self.head.push(b'\n');
            }
            self.head.extend_from_slice(truncation_line(omitted).as_bytes());
        }
        let tail_start = self.head.len();
        self.head.extend(self.tail.drain(..));
        self.shown = Some(Shown {
            len: self.head.len(),
            head_end,
            tail_start,
            omitted,
        });
        &self.head
    }

    /// Puts a delivery that was shown and will not be taken back as held
    /// output, as if it had never been laid out, so retrying a delivery holds
    /// no more than the allowance.
    pub(super) fn withdraw(&mut self) {
        let Some(shown) = self.shown.take() else {
            return;
        };
        let returned = self.head.split_off(shown.tail_start);
        self.head.truncate(shown.head_end);
        let mut later = std::mem::take(&mut self.tail);
        let later_omitted = std::mem::replace(&mut self.omitted, shown.omitted);
        self.append(&returned);
        if later_omitted > 0 {
            // Output since the delivery overflowed, so what it returned no
            // longer adjoins what is kept of the latest bytes.
            self.omitted += self.tail.len() + later_omitted;
            self.tail = later;
        } else {
            self.append(later.make_contiguous());
        }
    }

    /// How many bytes the last delivery was shown that it has not yet taken.
    pub(super) fn shown(&self) -> usize {
        self.shown.map_or(0, |shown| shown.len)
    }

    /// Drops the bytes a delivery showed, once it has committed.
    pub(super) fn delivered(&mut self, bytes: usize) {
        self.head.drain(..bytes);
        self.shown = None;
    }
}

#[cfg(test)]
mod tests;
