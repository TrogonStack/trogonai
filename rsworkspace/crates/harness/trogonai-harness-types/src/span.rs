//! Half-open byte ranges over composer text, and what edits do to them.
//!
//! Every range here is half-open: `start` is inside it and `end` is the first
//! byte after it. That is what makes an insertion at `end` land outside the
//! entity rather than at its last byte.

/// A half-open range of bytes in the raw composer text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Span {
    start: usize,
    end: usize,
}

impl Span {
    /// A span from `start` up to but not including `end`.
    ///
    /// `None` when `end` precedes `start`. Nothing downstream wants a backwards range, so it
    /// does not exist.
    #[must_use]
    pub const fn new(start: usize, end: usize) -> Option<Self> {
        if end < start {
            return None;
        }
        Some(Self { start, end })
    }

    /// The empty span at the start of the text.
    #[must_use]
    pub const fn empty() -> Self {
        Self { start: 0, end: 0 }
    }

    /// First byte of the range.
    #[must_use]
    pub const fn start(self) -> usize {
        self.start
    }

    /// First byte after the range.
    #[must_use]
    pub const fn end(self) -> usize {
        self.end
    }

    /// How many bytes the range covers.
    #[must_use]
    pub const fn len(self) -> usize {
        self.end - self.start
    }

    /// Whether the range covers nothing.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// Whether this marks actual text in an input of `input_len` bytes.
    ///
    /// An empty span marks no text, and a span reaching past the end marks text that is not
    /// there.
    #[must_use]
    pub const fn marks_text_in(self, input_len: usize) -> bool {
        !self.is_empty() && self.end <= input_len
    }

    /// Whether `offset` is strictly inside the range.
    ///
    /// Both edges are excluded, because the question this answers is where an
    /// edit lands: an edit at `start` or at `end` is beside the entity, and only
    /// one strictly between them is in it.
    #[must_use]
    pub const fn contains(self, offset: usize) -> bool {
        self.start < offset && offset < self.end
    }

    /// Whether the two ranges share at least one byte.
    #[must_use]
    pub const fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }

    /// Whether `inner` lies entirely within this range.
    #[must_use]
    pub const fn contains_span(self, inner: Self) -> bool {
        self.start <= inner.start && inner.end <= self.end
    }

    /// Where this range ends up after `byte_len` bytes are inserted at `at`.
    ///
    /// Insertion at `start` pushes the entity along; insertion at `end` leaves
    /// it alone. `None` means the insertion landed inside the entity, which
    /// destroys it rather than moving it, or that the text grew past what an
    /// offset can address.
    #[must_use]
    pub const fn after_insert(self, at: usize, byte_len: usize) -> Option<Self> {
        if byte_len == 0 || at >= self.end {
            return Some(self);
        }
        if at > self.start {
            return None;
        }
        match (self.start.checked_add(byte_len), self.end.checked_add(byte_len)) {
            (Some(start), Some(end)) => Some(Self { start, end }),
            _ => None,
        }
    }

    /// Where this range ends up after `deleted` is removed from the text.
    ///
    /// `None` means the deletion touched the entity, which destroys it. A
    /// deletion that covers nothing changes nothing.
    #[must_use]
    pub const fn after_delete(self, deleted: Self) -> Option<Self> {
        if deleted.is_empty() || deleted.start >= self.end {
            return Some(self);
        }
        if deleted.end <= self.start {
            let removed = deleted.len();
            return Some(Self {
                start: self.start - removed,
                end: self.end - removed,
            });
        }
        None
    }
}

/// Which image an attachment placeholder stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImageId(usize);

impl ImageId {
    /// The id as the number written into the placeholder text.
    #[must_use]
    pub const fn new(id: usize) -> Self {
        Self(id)
    }

    /// The underlying number.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

/// An image placeholder in the composer text, and where it sits.
///
/// It is not a kind of span, it is a thing that has one, and the rename is what stops
/// `token.span.span`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageToken {
    /// The bytes the placeholder occupies.
    pub span: Span,
    /// The image it stands for.
    pub id: ImageId,
}

#[cfg(test)]
mod tests;
