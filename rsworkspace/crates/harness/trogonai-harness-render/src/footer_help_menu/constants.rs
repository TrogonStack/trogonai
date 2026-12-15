use trogonai_harness_commands::SlashPresentationCategory;

pub(super) const ROOMY_HEADER_ROWS: u16 = 2;

pub(super) const INLINE_PICKER_COLUMN_GAP_WIDTH: usize = 4;

/// Maximum command rows shown in one help-menu window.
pub const MAX_VISIBLE_ITEMS: u16 = 20;

/// Maximum inline rows including the roomy header.
pub const MAX_INLINE_ROWS: u16 = ROOMY_HEADER_ROWS + MAX_VISIBLE_ITEMS;

// The tab strip finds a category by its declaration order, so that order must be the order of `ALL`.
const _: () = {
    let mut index = 0;
    while index < SlashPresentationCategory::ALL.len() {
        assert!(SlashPresentationCategory::ALL[index] as usize == index);
        index += 1;
    }
};
