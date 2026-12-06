use super::*;

pub(super) const HEADER_ROWS: u16 = 1;

pub(super) const ROOMY_TOP_GAP_ROWS: u16 = 1;

pub(super) const ITEM_ROWS: u16 = 1;

pub(super) const STATUS_GAP_ROWS: u16 = 1;

/// Maximum number of model choices shown at once.
pub const MAX_VISIBLE_ITEMS: u16 = 20;

/// Maximum inline model-menu rows including chrome and status.
pub const MAX_INLINE_ROWS: u16 = HEADER_ROWS + ROOMY_TOP_GAP_ROWS + MAX_VISIBLE_ITEMS + STATUS_GAP_ROWS + 1;

pub(super) const MODEL_PROVIDER_FILTER_COUNT: usize = ModelProviderFilter::ALL.len();
