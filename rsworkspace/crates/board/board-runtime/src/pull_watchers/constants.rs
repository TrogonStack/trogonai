pub(super) const STREAM: &str = "BOARD_PULL_WATCHERS";
pub(super) const PREFIX: &str = "trogonai.board.v1.pull_watchers";
pub(super) const RETRIES: u32 = 8;
pub(super) const INBOX_BATCH_MAX: usize = 50;
pub(super) const INBOX_HISTORY_MAX: usize = 500;
pub(super) const INBOX_EVENT_ID_MAX: usize = 300;
pub(super) const EXTERNAL_TARGET_MIN: usize = 3;
pub(super) const EXTERNAL_TARGET_MAX: usize = 300;
/// Legacy JSON entries carry no event id; replay gives each one an id derived from its sequence.
pub(super) const LEGACY_EVENT_ID_PREFIX: &str = "00000000-0000-0000-0000-";
