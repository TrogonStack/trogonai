//! The read-only footer panel behind `/status` and `/permissions`.
//!
//! The panel is composed for the frame's width into plain lines and then
//! windowed to however many rows the footer can spare, so a long panel scrolls
//! instead of pushing the end of the transcript off screen.

use trogonai_harness_commands::{InfoPanel, InfoPanelRow};
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_text::width::visible_width;

use crate::facade::{RESET_STYLE, RenderTheme};
use crate::row_text::append_single_line_ellipsized;

mod constants;
pub use constants::MAX_PANEL_ROWS;
use constants::{BULLET, LABEL_GAP, LABEL_SHARE_DIVISOR};

/// A composed panel and where its window starts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InfoPanelRows<'a> {
    /// Width-bounded lines, title first.
    pub lines: &'a [String],
    /// Index of the first visible line.
    pub scroll: usize,
}

impl InfoPanelRows<'_> {
    /// Whether the panel owns the footer.
    #[must_use]
    pub const fn active(&self) -> bool {
        !self.lines.is_empty()
    }

    /// Rows the panel asks for.
    #[must_use]
    pub fn row_count(&self) -> u16 {
        u16::try_from(self.lines.len()).unwrap_or(u16::MAX)
    }

    /// Rows of the window the panel is shown in: content, then the scroll
    /// hint when the content does not fit.
    #[must_use]
    pub fn window(&self, visible_rows: u16) -> Window {
        Window::new(self.lines.len(), self.scroll, usize::from(visible_rows))
    }
}

/// Which lines of a panel are shown in a given number of rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Window {
    /// First line shown.
    pub start: usize,
    /// How many lines are shown.
    pub shown: usize,
    /// Lines hidden above the window.
    pub above: usize,
    /// Lines hidden below the window.
    pub below: usize,
    /// Whether the last row is the scroll hint.
    pub hint_row: bool,
}

impl Window {
    /// Windows `total` lines scrolled to `scroll` into `visible` rows.
    #[must_use]
    pub fn new(total: usize, scroll: usize, visible: usize) -> Self {
        if total <= visible {
            return Self {
                start: 0,
                shown: total,
                above: 0,
                below: 0,
                hint_row: false,
            };
        }
        let hint_row = visible >= 2;
        let shown = Self::capacity(visible);
        let start = scroll.min(total - shown);
        Self {
            start,
            shown,
            above: start,
            below: total - start - shown,
            hint_row,
        }
    }

    /// The furthest a panel of `total` lines can scroll in `visible` rows.
    #[must_use]
    pub fn max_scroll(total: usize, visible: usize) -> usize {
        if total <= visible {
            0
        } else {
            total - Self::capacity(visible)
        }
    }

    fn capacity(visible: usize) -> usize {
        visible.saturating_sub(1).max(1)
    }
}

/// Composes every line of the panel for `width`, title first.
#[must_use]
pub fn compose_panel_lines(theme: &RenderTheme, panel: &InfoPanel, width: u16) -> Vec<String> {
    let width = usize::from(width);
    if width == 0 {
        return Vec::new();
    }
    let label_column = label_column(panel.rows(), width);
    let mut lines = vec![styled(&theme.selected_completion_style, &safe(panel.title()), width)];
    for row in panel.rows() {
        compose_row(theme, row, label_column, width, &mut lines);
    }
    lines
}

fn label_column(rows: &[InfoPanelRow], width: usize) -> usize {
    let widest = rows
        .iter()
        .map(|row| visible_width(&safe(row.label())))
        .max()
        .unwrap_or(0);
    (widest + LABEL_GAP).min((width / LABEL_SHARE_DIVISOR).max(LABEL_GAP + 1))
}

fn compose_row(theme: &RenderTheme, row: &InfoPanelRow, label_column: usize, width: usize, out: &mut Vec<String>) {
    let value_width = width.saturating_sub(label_column).max(1);
    let (prefix, hanging) = if row.is_bulleted() {
        (BULLET, BULLET.len())
    } else {
        ("", 0)
    };
    let mut value_lines = Vec::new();
    for line in row.lines() {
        for (index, wrapped) in wrap(&safe(line), value_width.saturating_sub(hanging).max(1))
            .into_iter()
            .enumerate()
        {
            let lead = if index == 0 {
                prefix.to_owned()
            } else {
                " ".repeat(hanging)
            };
            value_lines.push(format!("{lead}{wrapped}"));
        }
    }
    for (index, value) in value_lines.iter().enumerate() {
        let mut label = String::new();
        if index == 0 {
            append_single_line_ellipsized(
                &mut label,
                &safe(row.label()),
                label_column.saturating_sub(LABEL_GAP).max(1),
            );
        }
        let padding = label_column.saturating_sub(visible_width(&label));
        let mut line = String::new();
        line.push_str(&theme.dim_style);
        line.push_str(&label);
        line.push_str(RESET_STYLE);
        line.push_str(&" ".repeat(padding));
        append_single_line_ellipsized(&mut line, value, value_width);
        out.push(line);
    }
}

/// The text of one panel row, or the scroll hint when it is the last row of an
/// overflowing window.
#[must_use]
pub fn compose_panel_row(
    theme: &RenderTheme,
    rows: &InfoPanelRows<'_>,
    row_index: u16,
    visible_rows: u16,
    width: u16,
) -> String {
    let window = rows.window(visible_rows);
    let index = usize::from(row_index);
    if window.hint_row && index == usize::from(visible_rows) - 1 {
        return styled(&theme.dim_style, &hint(&window), usize::from(width));
    }
    if index >= window.shown {
        return String::new();
    }
    rows.lines.get(window.start + index).cloned().unwrap_or_default()
}

fn hint(window: &Window) -> String {
    match (window.above, window.below) {
        (0, below) => format!("\u{25bc} {below} more below"),
        (above, 0) => format!("\u{25b2} {above} more above"),
        (above, below) => format!("\u{25b2} {above} above  \u{25bc} {below} below"),
    }
}

fn safe(text: &str) -> String {
    TerminalSafe::encode(text.as_bytes(), usize::MAX).as_str().to_owned()
}

fn styled(style: &str, text: &str, width: usize) -> String {
    let mut row = String::from(style);
    append_single_line_ellipsized(&mut row, text, width);
    row.push_str(RESET_STYLE);
    row
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split(' ') {
        let mut word = word;
        loop {
            let separator = usize::from(!current.is_empty());
            if visible_width(&current) + separator + visible_width(word) <= width {
                if separator == 1 {
                    current.push(' ');
                }
                current.push_str(word);
                break;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                continue;
            }
            let split = split_at_width(word, width);
            lines.push(word[..split].to_owned());
            word = &word[split..];
            if word.is_empty() {
                break;
            }
        }
    }
    lines.push(current);
    lines
}

fn split_at_width(word: &str, width: usize) -> usize {
    let mut used = 0;
    for (index, scalar) in word.char_indices() {
        let cells = visible_width(scalar.encode_utf8(&mut [0; 4]));
        if used + cells > width && index > 0 {
            return index;
        }
        used += cells;
    }
    word.len()
}

#[cfg(test)]
mod tests;
