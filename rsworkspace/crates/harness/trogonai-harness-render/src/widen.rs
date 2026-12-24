//! Lossless integer conversions the standard library leaves fallible.

mod constants;

/// Widens a `u32` to `usize`, which the assertion in `constants` makes lossless.
pub(crate) const fn usize_from_u32(value: u32) -> usize {
    value as usize
}
