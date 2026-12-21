//! Shared frame geometry used by layout and surface ownership.

use crate::paint_plan::{CellOwner, FrameBand};

/// An inclusive, one-based rectangle spanning complete terminal rows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct FrameRect {
    /// First row in the rectangle.
    pub top: u16,
    /// Last row in the rectangle.
    pub bottom: u16,
}

impl FrameRect {
    /// Returns an empty rectangle.
    #[must_use]
    pub const fn empty() -> Self {
        Self { top: 0, bottom: 0 }
    }

    /// Returns whether the rectangle is empty.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.top == 0 && self.bottom == 0
    }

    /// Returns the number of rows in the rectangle.
    #[must_use]
    pub const fn height(self) -> u16 {
        if self.is_empty() { 0 } else { self.bottom - self.top + 1 }
    }

    /// Returns whether this rectangle contains a one-based row.
    #[must_use]
    pub const fn contains_row(self, row: u16) -> bool {
        !self.is_empty() && row >= self.top && row <= self.bottom
    }

    /// Converts this rectangle into an owned frame band.
    #[must_use]
    pub const fn to_band(self, owner: CellOwner) -> FrameBand {
        if self.is_empty() {
            FrameBand::empty(owner)
        } else {
            FrameBand {
                top: self.top,
                bottom: self.bottom,
                owner,
            }
        }
    }
}

#[cfg(test)]
mod tests;
