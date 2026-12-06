//! What a command wrote, when it wrote more than anyone can be shown.
//!
//! Nothing here reads a stream. Bytes arrive by being handed over, which is
//! what lets the whole shape be tested without running anything.
//!
//! Taking a snapshot consumes the preview rather than emptying it in place. The
//! reference reads its two buffers with `toOwnedSlice`, so a second snapshot
//! reports the same byte count with nothing to show for it; a preview that has
//! been read is no longer a preview, and saying so in the type means nobody has
//! to find that out.
//!
//! The two ends are shown only when something was dropped, and whether
//! something was dropped is the byte count rather than whether the two halves
//! happen to abut. A preview whose budget was never reached holds a head and a
//! tail that overlap, and the overlap is subtracted rather than shown twice.

use trogonai_harness_text::{ModelText, utf8_prefix_end, utf8_suffix_start};

/// A bounded head and tail of a stream that may never end.
///
/// The two halves are filled by different rules: the head is written once and then closed, and
/// the tail is a window that slides. Both are capped, so a command writing gigabytes costs the
/// same as one writing kilobytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamPreview {
    /// The most the head and tail together may hold.
    max_bytes: usize,
    /// The most the head may hold.
    head_limit: usize,
    /// The most the tail may hold.
    tail_limit: usize,
    /// How much has gone past, whether or not it was kept.
    total_bytes: usize,
    /// The first bytes the stream produced.
    head: Vec<u8>,
    /// The last bytes the stream produced.
    tail: Vec<u8>,
}

impl StreamPreview {
    /// A preview that keeps at most `max_bytes`, split evenly between the ends.
    ///
    /// An odd budget gives the extra byte to the head, and a budget of zero keeps nothing,
    /// which is still a preview: it counts what went past so the caller can say how much was
    /// dropped.
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        let head_limit = if max_bytes == 0 { 0 } else { max_bytes.div_ceil(2) };
        Self {
            max_bytes,
            head_limit,
            tail_limit: max_bytes.saturating_sub(head_limit),
            total_bytes: 0,
            head: Vec::new(),
            tail: Vec::new(),
        }
    }

    /// Takes the next bytes off the stream.
    pub fn append(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.total_bytes += bytes.len();

        if self.head.len() < self.head_limit {
            let take = (self.head_limit - self.head.len()).min(bytes.len());
            self.head.extend_from_slice(&bytes[..take]);
        }

        if self.tail_limit == 0 {
            return;
        }
        self.append_tail(bytes);
    }

    /// How much went past, whether or not it was kept.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Closes the preview and hands back what it kept.
    ///
    /// Taking the preview by value here means there is no second snapshot to take.
    ///
    /// When the middle was dropped, each end is cut back to a whole character: a
    /// half kept with a broken character in it is not text, and would be shown
    /// as nothing at all.
    #[must_use]
    pub fn finish(mut self) -> StreamPreviewSnapshot {
        if self.total_bytes > self.max_bytes {
            self.head.truncate(utf8_prefix_end(&self.head));
            self.tail.drain(..utf8_suffix_start(&self.tail));
        }
        StreamPreviewSnapshot {
            head: self.head,
            tail: self.tail,
            total_bytes: self.total_bytes,
            max_bytes: self.max_bytes,
        }
    }

    fn append_tail(&mut self, bytes: &[u8]) {
        if bytes.len() >= self.tail_limit {
            self.tail.clear();
            self.tail.extend_from_slice(&bytes[bytes.len() - self.tail_limit..]);
            return;
        }

        let overflow = (self.tail.len() + bytes.len()).saturating_sub(self.tail_limit);
        self.tail.drain(..overflow);
        self.tail.extend_from_slice(bytes);
    }
}

/// What a preview kept, once the stream it was watching ended.
///
/// Held as bytes rather than as text because a command's output is whatever the command wrote,
/// and deciding it is not text is a question for the moment somebody is shown it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamPreviewSnapshot {
    /// The first bytes the stream produced.
    head: Vec<u8>,
    /// The last bytes the stream produced.
    tail: Vec<u8>,
    /// How much went past, whether or not it was kept.
    total_bytes: usize,
    /// The most the preview was allowed to keep.
    max_bytes: usize,
}

impl StreamPreviewSnapshot {
    /// How much went past, whether or not it was kept.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Whether anything was dropped between the two ends.
    #[must_use]
    pub const fn is_truncated(&self) -> bool {
        self.total_bytes > self.max_bytes
    }

    /// The stream as the model is shown it, inside a labelled envelope.
    ///
    /// A stream that produced nothing gets no envelope at all rather than an empty one, because
    /// an empty envelope reads as a command that answered.
    #[must_use]
    pub fn envelope(&self, label: &str) -> String {
        if self.total_bytes == 0 {
            return String::new();
        }
        format!("<{label}>\n{}</{label}>\n", self.text())
    }

    /// The stream as the model is shown it, ending a line.
    ///
    /// Whole when nothing was dropped; otherwise its two ends, with a line between them saying
    /// how many bytes were left out.
    ///
    /// Whether the middle was dropped is answered by the byte count rather than
    /// by whether the two halves happen to abut: a preview whose budget was
    /// never reached still holds a head and a tail that overlap, and joining
    /// them without accounting for the overlap would show the middle twice.
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = String::new();
        if self.total_bytes == 0 {
            return text;
        }
        if self.is_truncated() {
            let omitted = self.total_bytes - self.head.len() - self.tail.len();
            push_kept(&mut text, &self.head);
            text.push_str(&truncation_line(omitted));
            push_kept(&mut text, &self.tail);
        } else {
            let overlap = (self.head.len() + self.tail.len()).saturating_sub(self.total_bytes);
            let mut whole = self.head.clone();
            if self.tail.len() > overlap {
                whole.extend_from_slice(&self.tail[overlap..]);
            }
            push_line(&mut text, ModelText::from_bytes(&whole).as_str());
        }
        text
    }
}

/// The line that stands in for the bytes dropped between two kept ends.
pub(crate) fn truncation_line(omitted: usize) -> String {
    format!("[... {omitted} bytes truncated ...]\n")
}

/// Writes one kept half, and nothing at all when that half is empty.
fn push_kept(text: &mut String, kept: &[u8]) {
    let safe = ModelText::from_bytes(kept);
    if safe.as_str().is_empty() {
        return;
    }
    push_line(text, safe.as_str());
}

/// Writes text that is to end a line, without doubling a newline it already has.
fn push_line(out: &mut String, text: &str) {
    out.push_str(text);
    if !text.ends_with('\n') {
        out.push('\n');
    }
}

#[cfg(test)]
mod tests;
