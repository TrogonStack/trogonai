pub const MAX_TTL_SECONDS: u32 = 3600;
pub const PREFIX: &str = "brdh_";
/// Each handle reservation is one subject under this scope, keyed by the token digest.
pub(super) const SCOPE: &str = "trogonai.board.v1.events.tenant.handles";
