//! Text kept under a ceiling by its two ends.
//!
//! A cap that keeps only the beginning of long output drops what usually
//! decides what happens next: the final test summary, the error that ended a
//! build. So past the ceiling the first third and the last two thirds are
//! kept, and the middle is replaced by a marker that says how much of it there
//! was.

use std::borrow::Cow;
use std::collections::VecDeque;

use crate::boundary::{backward_boundary, forward_boundary, utf8_prefix_end, utf8_suffix_start};

mod constants;
pub use constants::HEAD_SHARE;

/// Text cut to its two ends, with the size of the middle that was dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clipped<'t> {
    /// What survives, marker included when anything was dropped.
    pub text: Cow<'t, str>,
    /// Bytes of the original that are not in [`Self::text`].
    pub omitted_bytes: usize,
}

/// Cuts `text` to `max_bytes`, keeping its two ends around the marker
/// `marker(omitted_bytes)` returns.
///
/// The marker is charged against the cap. Its room is set aside before the cut
/// by asking for the marker of the worst case, every byte dropped, so `marker`
/// must not grow as the count it is given shrinks; a marker that only prints
/// the count, or ignores it, meets that. When the cap leaves no room for any of
/// the text, the marker is all that is returned, because a reader told nothing
/// about missing output acts as though there was none.
#[must_use]
pub fn clip_head_tail(text: &str, max_bytes: usize, marker: impl Fn(usize) -> String) -> Clipped<'_> {
    if text.len() <= max_bytes {
        return Clipped {
            text: Cow::Borrowed(text),
            omitted_bytes: 0,
        };
    }
    let worst = marker(text.len());
    let room = max_bytes.saturating_sub(worst.len());
    if room == 0 {
        return Clipped {
            text: Cow::Owned(worst),
            omitted_bytes: text.len(),
        };
    }
    let head_end = backward_boundary(text, room / HEAD_SHARE);
    let tail_start = forward_boundary(text, text.len() - (room - room / HEAD_SHARE));
    let omitted_bytes = tail_start - head_end;
    let marker = marker(omitted_bytes);
    let mut out = String::with_capacity(head_end + marker.len() + text.len() - tail_start);
    out.push_str(&text[..head_end]);
    out.push_str(&marker);
    out.push_str(&text[tail_start..]);
    Clipped {
        text: Cow::Owned(out),
        omitted_bytes,
    }
}

/// Output gathered a piece at a time, keeping at most `limit` bytes of it: how
/// it began and how it is ending.
///
/// For output that arrives in chunks and may never end, such as a process's
/// stdout or a script's console, where holding the whole and cutting it
/// afterwards would defeat the bound. Bytes go in rather than text, so a
/// character split between two chunks comes back whole.
#[derive(Debug, Clone)]
pub struct HeadTailBuffer {
    limit: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total_bytes: usize,
    /// The first byte after the head, once the head is full.
    after_head: Option<u8>,
    /// The latest byte dropped from in front of the tail.
    before_tail: Option<u8>,
}

impl HeadTailBuffer {
    /// Starts keeping output up to `limit` bytes.
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            limit,
            head: Vec::new(),
            tail: VecDeque::new(),
            total_bytes: 0,
            after_head: None,
            before_tail: None,
        }
    }

    const fn head_limit(&self) -> usize {
        self.limit / HEAD_SHARE
    }

    const fn tail_limit(&self) -> usize {
        self.limit - self.head_limit()
    }

    /// Adds the next bytes. Only the last bytes that fit are copied, so a large
    /// chunk costs no more memory than the limit.
    pub fn push(&mut self, mut chunk: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(chunk.len());
        let take = self.head_limit().saturating_sub(self.head.len()).min(chunk.len());
        self.head.extend_from_slice(&chunk[..take]);
        chunk = &chunk[take..];
        if self.after_head.is_none() {
            self.after_head = chunk.first().copied();
        }
        let room = self.tail_limit();
        let skipped = chunk.len().saturating_sub(room);
        let chunk_kept = &chunk[skipped..];
        let overflow = (self.tail.len() + chunk_kept.len()).saturating_sub(room);
        if skipped > 0 {
            self.before_tail = Some(chunk[skipped - 1]);
        } else if overflow > 0 {
            self.before_tail = self.tail.get(overflow - 1).copied();
        }
        self.tail.drain(..overflow);
        self.tail.extend(chunk_kept);
    }

    fn is_clipped(&self) -> bool {
        self.total_bytes > self.head.len() + self.tail.len()
    }

    /// The two kept ends as text, and how much fell between them.
    ///
    /// A character cut at either edge of the gap is dropped and counted with
    /// it; bytes that are not UTF-8 at all are replaced, as they would be
    /// anywhere else the model reads them.
    #[must_use]
    pub fn parts(&self) -> HeadTailParts {
        let (front, back) = self.tail.as_slices();
        let mut tail = Vec::with_capacity(self.tail.len());
        tail.extend_from_slice(front);
        tail.extend_from_slice(back);
        if !self.is_clipped() {
            let mut whole = self.head.clone();
            whole.extend_from_slice(&tail);
            return HeadTailParts {
                head: String::from_utf8_lossy(&whole).into_owned(),
                omitted_bytes: 0,
                tail: String::new(),
                head_ends_a_line: true,
                tail_starts_a_line: true,
            };
        }
        let head_end = utf8_prefix_end(&self.head);
        let tail_start = utf8_suffix_start(&tail);
        HeadTailParts {
            head: String::from_utf8_lossy(&self.head[..head_end]).into_owned(),
            omitted_bytes: self.total_bytes - head_end - (tail.len() - tail_start),
            tail: String::from_utf8_lossy(&tail[tail_start..]).into_owned(),
            head_ends_a_line: head_end == self.head.len() && self.after_head == Some(b'\n'),
            tail_starts_a_line: match tail_start.checked_sub(1) {
                Some(before) => tail[before] == b'\n',
                None => self.before_tail == Some(b'\n'),
            },
        }
    }
}

/// The two ends a [`HeadTailBuffer`] kept, as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadTailParts {
    /// How the output began; the whole of it when nothing was dropped.
    pub head: String,
    /// Bytes dropped between [`Self::head`] and [`Self::tail`].
    pub omitted_bytes: usize,
    /// How the output ended; empty when nothing was dropped.
    pub tail: String,
    head_ends_a_line: bool,
    tail_starts_a_line: bool,
}

impl HeadTailParts {
    /// Moves both edges of the gap to line ends, counting what that drops.
    ///
    /// A line cut short reads as a line the writer never wrote. An edge that
    /// already falls on a line end stays, and so does one whose move would
    /// leave nothing: a final line longer than the tail still shows its end.
    #[must_use]
    pub fn line_safe(mut self) -> Self {
        if self.omitted_bytes == 0 {
            return self;
        }
        if !self.head_ends_a_line
            && let Some(newline) = self.head.rfind('\n')
        {
            self.omitted_bytes += self.head.len() - newline - 1;
            self.head.truncate(newline + 1);
        }
        if !self.tail_starts_a_line
            && let Some(newline) = self.tail.find('\n')
            && newline + 1 < self.tail.len()
        {
            self.omitted_bytes += newline + 1;
            self.tail.drain(..=newline);
        }
        self
    }

    /// The head, then `marker(omitted_bytes)` if anything was dropped, then the
    /// tail.
    #[must_use]
    pub fn join(self, marker: impl FnOnce(usize) -> String) -> String {
        if self.omitted_bytes == 0 {
            return self.head;
        }
        let marker = marker(self.omitted_bytes);
        let mut out = self.head;
        out.reserve(marker.len() + self.tail.len());
        out.push_str(&marker);
        out.push_str(&self.tail);
        out
    }
}

#[cfg(test)]
mod tests;
