pub(super) const LISTING_ROWS: usize = 50_000;

// Finite but well above the listing, so every chunk runs the cap check without
// evicting: an unlimited cap would skip the check and hide its cost.
pub(super) const RETENTION_CAP: usize = 4 << 20;

pub(super) const CHUNK: &[u8] = b"more streamed text ";
