pub(super) const LABEL_GAP: usize = 2;

pub(super) const BULLET: &str = "- ";

/// A label column wider than this share of the frame starves the values.
pub(super) const LABEL_SHARE_DIVISOR: usize = 3;

/// The most rows the panel asks for before the picker budget trims it.
pub const MAX_PANEL_ROWS: u16 = 12;
