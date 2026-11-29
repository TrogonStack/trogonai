//! SGR presentation state: what a cell looks like, apart from its text.

use super::color::Color;

/// Which SGR toggles are on.
///
/// A flat struct of named toggles rather than a bitmask: every field here is a
/// real, independent SGR attribute, so there is nothing a richer type would
/// prove that this does not already say directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StyleFlags {
    /// `\x1b[1m`.
    pub bold: bool,
    /// `\x1b[2m`.
    pub dim: bool,
    /// `\x1b[3m`.
    pub italic: bool,
    /// `\x1b[4m`.
    pub underline: bool,
    /// `\x1b[7m`.
    pub reverse: bool,
    /// `\x1b[9m`.
    pub strike: bool,
}

impl StyleFlags {
    const BOLD: u8 = 1 << 0;
    const DIM: u8 = 1 << 1;
    const ITALIC: u8 = 1 << 2;
    const UNDERLINE: u8 = 1 << 3;
    const REVERSE: u8 = 1 << 4;
    const STRIKE: u8 = 1 << 5;

    /// The checkpoint wire form: one byte, one bit per flag.
    #[must_use]
    pub const fn to_byte(self) -> u8 {
        (self.bold as u8 * Self::BOLD)
            | (self.dim as u8 * Self::DIM)
            | (self.italic as u8 * Self::ITALIC)
            | (self.underline as u8 * Self::UNDERLINE)
            | (self.reverse as u8 * Self::REVERSE)
            | (self.strike as u8 * Self::STRIKE)
    }

    /// Reads the checkpoint wire form, which spells six flags in its six low
    /// bits. The two high bits belong to no flag, and a checkpoint that sets
    /// either of them is rejected before it reaches here.
    #[must_use]
    pub const fn from_byte(byte: u8) -> Self {
        Self {
            bold: byte & Self::BOLD != 0,
            dim: byte & Self::DIM != 0,
            italic: byte & Self::ITALIC != 0,
            underline: byte & Self::UNDERLINE != 0,
            reverse: byte & Self::REVERSE != 0,
            strike: byte & Self::STRIKE != 0,
        }
    }
}

/// A cell's complete SGR presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    /// Text colour.
    pub fg: Color,
    /// Background colour.
    pub bg: Color,
    /// Which of bold/dim/italic/underline/reverse/strike are on.
    pub flags: StyleFlags,
    /// Index into `Grid`'s hyperlink pool. `0` means no OSC 8 hyperlink;
    /// IDs `>= 1` map to a URL string the cell should be wrapped with when
    /// re-emitted by `diff_band`. IDs are grid-local; they survive `Grid`
    /// cloning because the pool is duplicated in lockstep.
    pub hyperlink_id: u32,
}

#[cfg(test)]
mod tests;
