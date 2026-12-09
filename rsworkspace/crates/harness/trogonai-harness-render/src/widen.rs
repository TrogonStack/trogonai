//! Lossless integer conversions the standard library leaves fallible.

const _: () = assert!(
    usize::BITS >= u32::BITS,
    "rendering counts columns and rows in u32 and indexes them as usize"
);

/// Widens a `u32` to `usize`, which the assertion above makes lossless.
pub(crate) const fn usize_from_u32(value: u32) -> usize {
    value as usize
}
