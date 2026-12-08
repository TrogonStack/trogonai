pub const DIRECT_ATTACHMENT_LIMIT: usize = 100 * 1024 * 1024;
pub(super) const TICKET_LIFETIME: u64 = 30 * 60;
/// How many times one read re-imports a legacy ticket that keeps changing underneath it.
pub(super) const IMPORT_ROUNDS: usize = 4;
