//! Navigation state of the `/usage` dashboard. The numbers come from
//! `trogonai_harness_usage::dashboard::Dashboard`; this only remembers which period the
//! model table lists, the selected model, and whether its detail screen is
//! open.

use trogonai_harness_usage::dashboard::Snapshot;
use trogonai_harness_usage::report::{ModelRow, Scope};
use trogonai_harness_usage::view::Period;

/// What `/usage` is looking at while it is on screen.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    /// Whether `/usage` is on screen.
    pub active: bool,
    /// The period the model table lists. Kept across opens.
    pub period: Period,
    /// The selected model, as an index into the listed period's models.
    pub selected_model: usize,
    /// The first model row on screen.
    pub model_window_start: usize,
    /// Whether the selected model's detail screen is open.
    pub detail: bool,
    /// What the dashboard last showed.
    pub snapshot: Option<Snapshot>,
    /// The dashboard generation `snapshot` was built from.
    pub generation: u64,
}

impl Default for State {
    fn default() -> Self {
        Self::closed(Period::Month)
    }
}

impl State {
    const fn closed(period: Period) -> Self {
        Self {
            active: false,
            period,
            selected_model: 0,
            model_window_start: 0,
            detail: false,
            snapshot: None,
            generation: 0,
        }
    }

    /// Puts `/usage` on screen, keeping the period it last listed.
    pub fn open(&mut self, snapshot: Snapshot, generation: u64) {
        *self = Self {
            active: true,
            snapshot: Some(snapshot),
            generation,
            ..Self::closed(self.period)
        };
    }

    /// Replaces the snapshot, keeping the selected model by name when it is
    /// still listed.
    pub fn replace(&mut self, snapshot: Snapshot, generation: u64) {
        let models = &snapshot.of(self.period).models;
        let found = self
            .selected_model_name()
            .and_then(|name| models.iter().position(|row| row.model == name));
        let selected = found.unwrap_or_else(|| self.selected_model.min(models.len().saturating_sub(1)));
        let keeps_scroll = snapshot.scope == Some(Scope::Codex);
        self.snapshot = Some(snapshot);
        self.generation = generation;
        self.selected_model = selected;
        if !keeps_scroll {
            self.model_window_start = self.model_window_start.min(selected);
        }
        if found.is_none() {
            self.detail = false;
        }
    }

    /// Takes `/usage` off screen, keeping the period it listed.
    pub fn close(&mut self) {
        *self = Self::closed(self.period);
    }

    /// Lists `period` in the model table. Each period lists other models, so
    /// the selection starts over. Returns whether anything changed.
    pub fn set_period(&mut self, period: Period) -> bool {
        if !self.active || self.detail || period == self.period {
            return false;
        }
        self.period = period;
        self.selected_model = 0;
        self.model_window_start = 0;
        true
    }

    /// ↑↓ in the table or on a detail screen. The Codex list has no
    /// selection, so ↑↓ scrolls it.
    pub fn move_model(&mut self, delta: i32, visible_model_rows: usize) -> bool {
        if !self.active || delta == 0 {
            return false;
        }
        if let Some(snapshot) = &self.snapshot
            && snapshot.scope == Some(Scope::Codex)
        {
            let total = snapshot.codex_model_shares(self.period).len();
            return self.scroll_codex(total, delta, visible_model_rows);
        }
        let count = self.listed_models().len();
        if count == 0 {
            return false;
        }
        let next = if delta > 0 {
            self.selected_model.saturating_add(1).min(count - 1)
        } else {
            self.selected_model.saturating_sub(1)
        };
        if next == self.selected_model {
            return false;
        }
        self.selected_model = next;
        self.keep_selection_visible(visible_model_rows);
        true
    }

    /// Enter: the selected model's detail screen.
    pub fn open_detail(&mut self) -> bool {
        if !self.active || self.detail || self.listed_models().is_empty() {
            return false;
        }
        self.detail = true;
        true
    }

    /// Esc on a detail screen: back to the table.
    pub fn close_detail(&mut self) -> bool {
        if !self.detail {
            return false;
        }
        self.detail = false;
        true
    }

    /// The models the table lists for the current period.
    #[must_use]
    pub fn listed_models(&self) -> &[ModelRow] {
        self.snapshot
            .as_ref()
            .map_or(&[], |snapshot| &snapshot.of(self.period).models)
    }

    /// The name of the selected model, when one is listed.
    #[must_use]
    pub fn selected_model_name(&self) -> Option<&str> {
        self.listed_models()
            .get(self.selected_model)
            .map(|row| row.model.as_str())
    }

    fn scroll_codex(&mut self, total: usize, delta: i32, visible_model_rows: usize) -> bool {
        let last_start = total.saturating_sub(visible_model_rows.max(1));
        let start = self.model_window_start.min(last_start);
        let next = if delta > 0 {
            start.saturating_add(1).min(last_start)
        } else {
            start.saturating_sub(1)
        };
        if next == self.model_window_start {
            return false;
        }
        self.model_window_start = next;
        true
    }

    fn keep_selection_visible(&mut self, visible_model_rows: usize) {
        let visible = visible_model_rows.max(1);
        if self.selected_model < self.model_window_start {
            self.model_window_start = self.selected_model;
        } else if self.selected_model >= self.model_window_start.saturating_add(visible) {
            self.model_window_start = self.selected_model - (visible - 1);
        }
    }
}

#[cfg(test)]
#[path = "usage_menu_tests.rs"]
mod tests;
