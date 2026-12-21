//! What `/usage` shows for one period, built from a cache entry. Today's
//! numbers count only when they belong to the current UTC day.

use trogonai_harness_types::time::UnixMillis;

use crate::cache::Entry;
use crate::day::UtcDay;
use crate::report::{self, Budget, ModelRow, Totals};

/// A stretch of days `/usage` adds up, each ending today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Period {
    /// Today, in UTC.
    Today,
    /// Today and the six days before it.
    Days7,
    /// The calendar month so far, in UTC; matches a monthly budget.
    Month,
}

impl Period {
    /// Every period, in the order they are shown.
    pub const ALL: [Self; 3] = [Self::Today, Self::Days7, Self::Month];

    /// The name a person types and reads.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Days7 => "7d",
            Self::Month => "month",
        }
    }

    /// The period a label names.
    #[must_use]
    pub fn from_label(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|period| period.label() == label)
    }

    /// The period after this one, wrapping.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Today => Self::Days7,
            Self::Days7 => Self::Month,
            Self::Month => Self::Today,
        }
    }

    /// The period before this one, wrapping.
    #[must_use]
    pub const fn previous(self) -> Self {
        match self {
            Self::Today => Self::Month,
            Self::Days7 => Self::Today,
            Self::Month => Self::Days7,
        }
    }

    /// The first day of this period when it ends on `today`.
    #[must_use]
    pub const fn first_day(self, today: UtcDay) -> UtcDay {
        match self {
            Self::Today => today,
            Self::Days7 => today.plus(-6),
            Self::Month => today.month_start(),
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Today => 0,
            Self::Days7 => 1,
            Self::Month => 2,
        }
    }
}

/// One period's numbers.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    /// Which period.
    pub period: Period,
    /// Per-model numbers, highest cost first, or most tokens first for
    /// The runtime's own record, which tracks no cost.
    pub models: Vec<ModelRow>,
    /// The sum over every model.
    pub totals: Totals,
    /// Whether today's numbers are present for the current UTC day.
    pub today_current: bool,
    /// For 7d and month: whether the finished days were fetched today.
    pub finished_current: bool,
    /// When today's numbers were fetched, if any are shown.
    pub fetched_at: Option<UnixMillis>,
    /// The member's budget, when AI Gateway reported one.
    pub budget: Option<Budget>,
}

impl View {
    /// Nothing is cached yet for this period.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.today_current && (self.period == Period::Today || !self.finished_current) && self.models.is_empty()
    }
}

/// The view of `period` at `now`.
#[must_use]
pub fn build(entry: Option<&Entry>, period: Period, now: UnixMillis) -> View {
    let day = UtcDay::of(now);
    let today = entry.and_then(|e| e.today.as_ref()).filter(|t| t.day == day);
    let finished = entry.and_then(|e| e.finished.as_ref());
    let finished_rows: &[ModelRow] = match (period, finished) {
        (Period::Today, _) | (_, None) => &[],
        (Period::Days7, Some(f)) => &f.days_7,
        (Period::Month, Some(f)) => &f.month,
    };
    let today_rows: &[ModelRow] = today.map_or(&[], |t| &t.models);

    let mut models: Vec<ModelRow> = Vec::new();
    let mut totals = Totals::default();
    for row in finished_rows.iter().chain(today_rows) {
        totals.add(&row.totals);
        match models.iter_mut().find(|m| m.model == row.model) {
            Some(existing) => existing.totals.add(&row.totals),
            None => models.push(row.clone()),
        }
    }
    report::sort_by_cost(&mut models);

    View {
        period,
        models,
        totals,
        today_current: today.is_some(),
        finished_current: finished.is_some_and(|f| f.day == day),
        fetched_at: today.map(|t| t.at_ms),
        budget: entry.and_then(|e| e.budget.as_ref()).map(|b| b.value),
    }
}

/// A view per period.
#[derive(Debug, Clone, PartialEq)]
pub struct Views([View; 3]);

impl Views {
    /// Every period's view at `now`.
    #[must_use]
    pub fn build(entry: Option<&Entry>, now: UnixMillis) -> Self {
        Self(Period::ALL.map(|period| build(entry, period, now)))
    }

    /// The view of `period`.
    #[must_use]
    pub const fn of(&self, period: Period) -> &View {
        &self.0[period.index()]
    }

    /// The same views with each period's models ordered by tokens.
    #[must_use]
    pub fn by_tokens(mut self) -> Self {
        for view in &mut self.0 {
            report::sort_by_tokens(&mut view.models);
        }
        self
    }
}

#[cfg(test)]
mod tests;
