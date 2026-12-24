pub(super) const PAGE: usize = 4096;
/// Legacy 1 MHz board-clock outputs keep this magic so existing readers stay byte-compatible.
pub(super) const LEGACY_MAGIC: &[u8; 8] = b"TRGARM24";
pub(super) const DARWIN_MAGIC: &[u8; 8] = b"TRGARM25";
