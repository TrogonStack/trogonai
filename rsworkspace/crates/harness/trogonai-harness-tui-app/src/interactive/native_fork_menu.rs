//! The `/fork` menu: the prompts a session can be started again from.

use trogonai_harness_render::facade::{RESET_STYLE, RenderTheme};
use trogonai_harness_render::row_text::append_single_line_ellipsized;
use trogonai_harness_session::fork::ForkPoint;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::{MenuStep, SessionId};

mod constants;

use constants::HEADER;

/// The prompts of the session being forked, with the one under the cursor.
#[derive(Debug, Default)]
pub(super) struct ForkMenu {
    source: Option<SessionId>,
    points: Vec<ForkPoint>,
    selected: usize,
}

impl ForkMenu {
    /// Opens on the latest prompt, since forking there changes the least.
    pub(super) fn open(&mut self, source: SessionId, points: Vec<ForkPoint>) {
        self.selected = points.len().saturating_sub(1);
        self.points = points;
        self.source = Some(source);
    }

    pub(super) fn close(&mut self) {
        *self = Self::default();
    }

    pub(super) fn is_open(&self) -> bool {
        !self.points.is_empty()
    }

    pub(super) fn step(&mut self, step: MenuStep) {
        let count = self.points.len();
        if count == 0 {
            return;
        }
        self.selected = match step {
            MenuStep::Next => (self.selected + 1) % count,
            MenuStep::Previous => (self.selected + count - 1) % count,
        };
    }

    pub(super) fn choice(&self) -> Option<(&SessionId, &ForkPoint)> {
        Some((self.source.as_ref()?, self.points.get(self.selected)?))
    }

    /// Width-bounded rows, header first, windowed around the selection.
    pub(super) fn rows(&self, theme: &RenderTheme, width: u16, row_budget: u16) -> Vec<String> {
        if !self.is_open() || width == 0 {
            return Vec::new();
        }
        let width = usize::from(width);
        let visible = usize::from(row_budget).saturating_sub(1).max(1);
        let start = (self.selected + 1)
            .saturating_sub(visible)
            .min(self.points.len().saturating_sub(visible));
        let mut rows = vec![Self::styled(&theme.selected_completion_style, HEADER, width)];
        rows.extend(
            self.points
                .iter()
                .enumerate()
                .skip(start)
                .take(visible)
                .map(|(index, point)| {
                    let selected = index == self.selected;
                    let label = format!(
                        "{} {}. {}",
                        if selected { '>' } else { ' ' },
                        point.turn(),
                        TerminalSafe::encode(point.prompt().as_bytes(), usize::MAX).as_str(),
                    );
                    let style = if selected {
                        &theme.selected_completion_style
                    } else {
                        &theme.dim_style
                    };
                    Self::styled(style, &label, width)
                }),
        );
        rows
    }

    fn styled(style: &str, text: &str, width: usize) -> String {
        let mut row = String::from(style);
        append_single_line_ellipsized(&mut row, text, width);
        row.push_str(RESET_STYLE);
        row
    }
}

#[cfg(test)]
mod tests;
