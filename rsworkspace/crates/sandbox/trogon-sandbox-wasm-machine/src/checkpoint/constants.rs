pub(super) const MAGIC: &[u8; 8] = b"TRGVM001";
pub(crate) const HEADER: usize = MAGIC.len() + 3 * 32;
