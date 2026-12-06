//! A cell's foreground or background, as SGR left it.

/// One color slot of a cell's style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Color {
    /// No color was ever set, or it was reset.
    #[default]
    Default,
    /// Indexed palette colour (0..255) from `\x1b[3Nm`, `\x1b[4Nm`,
    /// `\x1b[9Nm`, `\x1b[10Nm`, or `\x1b[38;5;N` / `\x1b[48;5;N`.
    Indexed(u8),
    /// Truecolor from `\x1b[38;2;R;G;Bm` / `\x1b[48;2;R;G;Bm`.
    Rgb {
        /// Red channel.
        r: u8,
        /// Green channel.
        g: u8,
        /// Blue channel.
        b: u8,
    },
}
