pub const MAX_TTL_SECONDS: u32 = 3600;
pub const PREFIX: &str = "brdh_";
/// Each handle reservation is one subject under this scope, keyed by the token digest.
pub(super) const SCOPE: &str = "trogonai.board.v1.events.tenant.handles";
/// Retired bucket that stored handles before the reservation stream. Read only for backfill.
pub(super) const LEGACY_BUCKET: &str = "board-handles";
