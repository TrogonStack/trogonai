//! Picking one session out of every session on the machine.

use crate::constants::MS_PER_DAY;
use crate::constants::MS_PER_HOUR;
use crate::constants::MS_PER_MINUTE;
pub use crate::constants::UNKNOWN_WORKSPACE;
use trogonai_harness_text::menu_query::{Field, Query, Tier, filter_floor};
use trogonai_harness_types::time::UnixMillis;

use crate::layout::WorkspaceRoot;
use crate::store_types::SessionSummary;

/// How far a listing has got towards having something to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoadState {
    /// The sessions are still being read off disk.
    #[default]
    Loading,
    /// The sessions are there to be shown.
    Ready,
    /// Reading them did not work.
    Failed,
}

/// Why a session a person picked could not be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeFailure {
    /// Another run of the runtime has it open.
    OpenElsewhere,
    /// Somebody is writing to it right now.
    BeingUpdated,
    /// It cannot be read at all.
    Unavailable,
}

/// How many of these sessions the query leaves on screen.
#[must_use]
pub fn filtered_count(summaries: &[SessionSummary], query: &str) -> usize {
    matching(summaries, query).count()
}

/// The session shown at a row, counting only the ones the query left.
///
/// The index is a position on screen rather than a position in `summaries`,
/// because the query decides what a row is.
#[must_use]
pub fn summary_at<'listing>(
    summaries: &'listing [SessionSummary],
    query: &str,
    display_index: usize,
) -> Option<&'listing SessionSummary> {
    matching(summaries, query).nth(display_index)
}

/// The project to show a session under.
///
/// A session that has moved shows where it is now; one that has only ever been
/// somewhere else shows where it started; one that says neither is shown as
/// belonging nowhere, because a blank column reads as a bug.
#[must_use]
pub fn workspace_path(summary: &SessionSummary) -> &str {
    summary
        .workspace_root
        .as_ref()
        .or(summary.origin_workspace_root.as_ref())
        .map_or(UNKNOWN_WORKSPACE, WorkspaceRoot::as_str)
}

pub(crate) fn match_query(summary: &SessionSummary, query: &Query<'_>) -> Option<(Tier, usize)> {
    query.rank(&[
        Field::name(summary.display_title()),
        Field::text(workspace_path(summary)),
        Field::text(summary.preview.as_deref().unwrap_or("")),
    ])
}

fn matching<'a>(summaries: &'a [SessionSummary], query: &str) -> impl Iterator<Item = &'a SessionSummary> {
    let query = Query::new(query);
    let floor = filter_floor(summaries.iter().map(|summary| match_query(summary, &query)));
    summaries
        .iter()
        .filter(move |summary| match_query(summary, &query).is_some_and(|(tier, _)| tier >= floor))
}

/// How long ago a session was last written, to the coarseness a list shows.
///
/// A clock that has gone backwards reports no time at all rather than a
/// negative one, because a session written in the future is a wrong clock and
/// not a fact about the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityAge {
    /// Less than a minute.
    JustNow,
    /// Whole minutes, under an hour.
    Minutes(i64),
    /// Whole hours, under a day.
    Hours(i64),
    /// Whole days.
    Days(i64),
}

impl ActivityAge {
    /// How long ago `updated_at` was, as of `now`.
    #[must_use]
    pub fn since(updated_at: UnixMillis, now: UnixMillis) -> Self {
        let delta = now.as_millis().saturating_sub(updated_at.as_millis()).max(0);
        if delta < MS_PER_MINUTE {
            Self::JustNow
        } else if delta < MS_PER_HOUR {
            Self::Minutes(delta / MS_PER_MINUTE)
        } else if delta < MS_PER_DAY {
            Self::Hours(delta / MS_PER_HOUR)
        } else {
            Self::Days(delta / MS_PER_DAY)
        }
    }

    /// The age as a list shows it, with room for the word.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::JustNow => "just now".to_owned(),
            Self::Minutes(minutes) => format!("{minutes}m ago"),
            Self::Hours(hours) => format!("{hours}h ago"),
            Self::Days(days) => format!("{days}d ago"),
        }
    }

    /// The same buckets for a line with no room to spare.
    #[must_use]
    pub fn compact_label(&self) -> String {
        match self {
            Self::JustNow => "now".to_owned(),
            Self::Minutes(minutes) => format!("{minutes}m"),
            Self::Hours(hours) => format!("{hours}h"),
            Self::Days(days) => format!("{days}d"),
        }
    }
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
