/// The default page size when a caller does not specify one.
pub const DEFAULT_LIMIT: usize = 5;

/// The largest page a caller may request.
pub const MAX_LIMIT: usize = 20;

/// The longest continuation cursor the retriever accepts.
pub const MAX_CURSOR_BYTES: usize = 160;

pub(super) const PRIMARY_WEIGHT: f64 = 3.0;

pub(super) const K1: f64 = 1.2;

pub(super) const B: f64 = 0.75;

pub(super) const MIN_SECONDARY_EVIDENCE_TOKEN_BYTES: usize = 4;

pub(super) const RARE_SHORT_TOKEN_CATALOG_DIVISOR: usize = 32;
