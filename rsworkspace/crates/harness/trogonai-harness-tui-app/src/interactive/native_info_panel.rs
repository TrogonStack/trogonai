//! The footer panel `/status` and `/permissions` open, until it is dismissed.

use std::sync::atomic::{AtomicBool, Ordering};

use trogonai_harness_commands::{InfoPanel, InfoPanelRow};
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::footer_info_panel::{MAX_PANEL_ROWS, Window, compose_panel_lines};
use trogonai_harness_render::picker_presentation::inline_picker_row_budget_capped;
use trogonai_harness_types::MenuStep;
use trogonai_harness_types::SessionId;

/// The open panel and how far it is scrolled.
#[derive(Debug, Default)]
pub(super) struct NativeInfoPanel {
    panel: Option<InfoPanel>,
    scroll: usize,
    /// A scroll that has not been painted yet. Further input waits so a
    /// buffered repeat cannot skip a line the footer can show.
    frame_boundary: AtomicBool,
}

impl NativeInfoPanel {
    pub(super) fn open(&mut self, panel: InfoPanel) {
        self.panel = Some(panel);
        self.scroll = 0;
        self.frame_boundary.store(false, Ordering::Release);
    }

    /// Session I/O temporarily checks out the writable owner, so an opening
    /// snapshot can miss it until the next native frame.
    pub(super) fn refresh_status_session(&mut self, id: &SessionId, saved: bool) {
        let Some(panel) = self.panel.as_ref().filter(|panel| panel.title() == "Status") else {
            return;
        };
        let state = if saved { "saved" } else { "not saved yet" };
        let row = InfoPanelRow::text("Session", format!("{id} ({state})"));
        if panel.rows().first() == Some(&row) {
            return;
        }
        let mut rows = panel.rows().to_vec();
        let Some(session) = rows.first_mut() else {
            return;
        };
        *session = row;
        self.panel = Some(InfoPanel::new("Status", rows));
    }

    pub(super) fn close(&mut self) {
        *self = Self::default();
    }

    pub(super) const fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    pub(super) const fn panel(&self) -> Option<&InfoPanel> {
        self.panel.as_ref()
    }

    pub(super) const fn scroll(&self) -> usize {
        self.scroll
    }

    /// Moves one line, never past what the footer can show of `line_count`.
    pub(super) fn step(&mut self, step: MenuStep, line_count: usize, terminal_rows: u16) {
        let visible = inline_picker_row_budget_capped(terminal_rows, 0, 0, MAX_PANEL_ROWS);
        let furthest = Window::max_scroll(line_count, usize::from(visible));
        let next = match step {
            MenuStep::Next => self.scroll.saturating_add(1).min(furthest),
            MenuStep::Previous => self.scroll.saturating_sub(1),
        };
        if next != self.scroll {
            self.scroll = next;
            self.frame_boundary.store(true, Ordering::Release);
        }
    }

    pub(super) fn take_frame_boundary(&self) -> bool {
        self.frame_boundary.swap(false, Ordering::AcqRel)
    }

    /// The panel's lines for `width`, empty while it is closed.
    pub(super) fn lines(&self, width: u16) -> Vec<String> {
        self.panel.as_ref().map_or_else(Vec::new, |panel| {
            compose_panel_lines(&RenderTheme::default(), panel, width)
        })
    }
}

#[cfg(test)]
mod tests;
