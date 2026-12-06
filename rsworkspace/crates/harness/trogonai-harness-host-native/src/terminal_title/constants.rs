/// Prefix every native terminal title carries after the OSC opener.
pub const TERMINAL_TITLE_DISPLAY_PREFIX: &str = "trogonai-agent ";

/// The most bytes one title may occupy, prefix included.
pub const TERMINAL_TITLE_MAX_CONTENT_BYTES: usize = 128;

/// How much of the label may follow the display prefix.
pub const TERMINAL_TITLE_MAX_LABEL_BYTES: usize =
    TERMINAL_TITLE_MAX_CONTENT_BYTES - TERMINAL_TITLE_DISPLAY_PREFIX.len();

pub(super) const TERMINAL_TITLE_OSC_PREFIX: &[u8] = b"\x1b]2;";

/// The sequence that hands the title back to the terminal.
pub const CLEAR_TITLE: &[u8] = b"\x1b]2;\x07";

pub(super) const TRUNCATION_MARKER: &str = "...";
