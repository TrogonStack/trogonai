//! Which transcript entry a row belongs to.

/// The identity of one transcript entry.
///
/// A row index and an entry identity are both counted in small numbers and mean
/// nothing like each other; the nearest-entry search reads both in the same
/// breath, which is where handing over the wrong one would go unnoticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntryId(u32);

impl EntryId {
    /// Names an entry.
    #[must_use]
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    /// The number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}
