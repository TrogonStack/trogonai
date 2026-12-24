//! Where a reader has got to in a terminal session's raw output.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

/// How far a reader has got through a terminal session's raw output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RawCursor {
    segment: NonZeroU64,
    offset: u64,
}

impl RawCursor {
    /// A cursor `offset` bytes into `segment`.
    #[must_use]
    pub const fn new(segment: NonZeroU64, offset: u64) -> Self {
        Self { segment, offset }
    }

    /// Which segment.
    #[must_use]
    pub const fn segment(self) -> u64 {
        self.segment.get()
    }

    /// How far into it, in bytes.
    #[must_use]
    pub const fn offset(self) -> u64 {
        self.offset
    }
}

/// A range whose ends are not in one segment, or whose end is before its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a range of raw output runs forward inside one segment")]
pub struct InvalidRawRangeError;

/// The name [`InvalidRawRangeError`] had before every error type ended in `Error`.
pub type InvalidRawRange = InvalidRawRangeError;

/// A stretch of one segment's raw output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "RawRangeWire", into = "RawRangeWire")]
pub struct RawRange {
    start: RawCursor,
    end: RawCursor,
}

impl RawRange {
    /// A range from `start` to `end`.
    ///
    /// # Errors
    ///
    /// [`InvalidRawRangeError`] when the two are in different segments or the end is
    /// before the start. A range that spanned segments would name bytes that
    /// were never adjacent.
    pub const fn new(start: RawCursor, end: RawCursor) -> Result<Self, InvalidRawRangeError> {
        if start.segment() != end.segment() || start.offset > end.offset {
            Err(InvalidRawRangeError)
        } else {
            Ok(Self { start, end })
        }
    }

    /// Where it begins.
    #[must_use]
    pub const fn start(self) -> RawCursor {
        self.start
    }

    /// Where it ends.
    #[must_use]
    pub const fn end(self) -> RawCursor {
        self.end
    }
}

/// Output that was dropped, but where the reader was already past it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a gap begins before the output that is still there")]
pub struct InvalidRawGapError;

/// The name [`InvalidRawGapError`] had before every error type ended in `Error`.
pub type InvalidRawGap = InvalidRawGapError;

/// Output a reader asked for that is no longer kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "RawGapWire", into = "RawGapWire")]
pub struct RawGap {
    missing_from: RawCursor,
    available_from: RawCursor,
}

impl RawGap {
    /// A gap beginning at `missing_from` and ending where output resumes.
    ///
    /// # Errors
    ///
    /// [`InvalidRawGapError`] when the resumption is not after the gap's start. A
    /// gap that did not run forward would name no missing bytes at all.
    pub fn new(missing_from: RawCursor, available_from: RawCursor) -> Result<Self, InvalidRawGapError> {
        if missing_from < available_from {
            Ok(Self {
                missing_from,
                available_from,
            })
        } else {
            Err(InvalidRawGapError)
        }
    }

    /// The first byte that is gone.
    #[must_use]
    pub const fn missing_from(self) -> RawCursor {
        self.missing_from
    }

    /// The first byte that is still there.
    #[must_use]
    pub const fn available_from(self) -> RawCursor {
        self.available_from
    }
}

/// A range as it is written down, which is two cursors and no promise.
#[derive(Serialize, Deserialize)]
struct RawRangeWire {
    start: RawCursor,
    end: RawCursor,
}

impl TryFrom<RawRangeWire> for RawRange {
    type Error = InvalidRawRangeError;

    fn try_from(wire: RawRangeWire) -> Result<Self, Self::Error> {
        Self::new(wire.start, wire.end)
    }
}

impl From<RawRange> for RawRangeWire {
    fn from(range: RawRange) -> Self {
        Self {
            start: range.start,
            end: range.end,
        }
    }
}

/// A gap as it is written down, which is two cursors and no promise.
#[derive(Serialize, Deserialize)]
struct RawGapWire {
    missing_from: RawCursor,
    available_from: RawCursor,
}

impl TryFrom<RawGapWire> for RawGap {
    type Error = InvalidRawGapError;

    fn try_from(wire: RawGapWire) -> Result<Self, Self::Error> {
        Self::new(wire.missing_from, wire.available_from)
    }
}

impl From<RawGap> for RawGapWire {
    fn from(gap: RawGap) -> Self {
        Self {
            missing_from: gap.missing_from,
            available_from: gap.available_from,
        }
    }
}

#[cfg(test)]
mod tests;
