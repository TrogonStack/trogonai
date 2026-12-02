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
    /// How much of the head a pending delivery was shown.
    shown: usize,
    /// The latest bytes, at most the tail's share of the allowance.
    tail: VecDeque<u8>,
    /// Bytes dropped between the head and the tail.
    omitted: usize,
}

impl RetainedOutput {
    pub(super) const fn new(limit: usize) -> Self {
        Self {
            limit,
            head: Vec::new(),
            shown: 0,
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
            // where the rest of it follows.
            let keep = utf8_prefix_end(&self.head).max(self.shown);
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
        self.tail.extend(chunk);
        let overflow = self.tail.len().saturating_sub(self.tail_limit());
        self.tail.drain(..overflow);
        self.omitted += overflow;
        overflow > 0
    }

    /// The bytes a delivery shows: everything held, with a line where the
    /// middle was dropped saying how much of it there was.
    ///
    /// What is returned stays in place, unchanged, until [`Self::delivered`]
    /// takes it: later output is added after it and never cuts into it.
    pub(super) fn pending(&mut self) -> &[u8] {
        // A delivery that was shown and never taken is offered again as it was:
        // later output waits in the tail, which stays bounded, so asking again
        // and again holds no more.
        if self.shown > 0 {
            return &self.head[..self.shown];
        }
        if self.omitted > 0 {
            let partial = utf8_suffix_start(self.tail.make_contiguous());
            self.tail.drain(..partial);
            self.omitted += partial;
            // Bytes already shown end that delivery, not a line of this one.
            if self.head.len() > self.shown && self.head.last().is_some_and(|byte| *byte != b'\n') {
                self.head.push(b'\n');
            }
            self.head.extend_from_slice(truncation_line(self.omitted).as_bytes());
            self.omitted = 0;
        }
        self.head.extend(self.tail.drain(..));
        self.shown = self.head.len();
        &self.head
    }

    /// How many bytes the last delivery was shown that it has not yet taken.
    pub(super) const fn shown(&self) -> usize {
        self.shown
    }

    /// Drops the first `bytes` a delivery showed, once it has committed.
    pub(super) fn delivered(&mut self, bytes: usize) {
        self.head.drain(..bytes);
        self.shown = self.shown.saturating_sub(bytes);
    }
}

#[cfg(test)]
mod tests;
