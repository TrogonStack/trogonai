pub(super) const HEADER_ROWS: u16 = 1;

pub(super) const ROOMY_TOP_GAP_ROWS: u16 = 1;

pub(super) const TITLE_ROWS: u16 = 1;

pub(super) const PATH_ROWS: u16 = 0;

pub(super) const ITEM_GAP_ROWS: u16 = 0;

/// What the footer says while the chosen session is being opened.
pub(super) const RESUMING_TEXT: &str = "Opening this session… Esc to cancel.";

/// Maximum session rows shown in one inline menu window.
pub const MAX_VISIBLE_ITEMS: u16 = 20;

/// Maximum inline session-menu rows including header and gap.
pub const MAX_INLINE_ROWS: u16 = HEADER_ROWS + ROOMY_TOP_GAP_ROWS + MAX_VISIBLE_ITEMS;
