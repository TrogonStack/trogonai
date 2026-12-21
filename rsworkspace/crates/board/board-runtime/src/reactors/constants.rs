pub(super) const STREAM: &str = "BOARD_REACTORS";
pub(super) const SUBJECTS: &str = "trogonai.board.v1.reactors.>";
pub(super) const SCOPE: &str = "trogonai.board.v1.reactors";
/// Snapshot key space of the reactor streams. Board ids start with `brd_` or legacy `brd-`, so it never meets a
/// board's own snapshot keys.
pub(super) const SNAPSHOTS: &str = "reactors";
pub(super) const CONFLICT_RETRIES: u32 = 10;
