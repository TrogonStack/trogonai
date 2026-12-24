//! Reading a directory of sessions into a list somebody can page through.
//!
//! A listing is built by reading every session's summary off disk, which is a
//! scan over files nobody is holding still. Some of those files are half
//! written, or written by a newer runtime, or not sessions at all; a scan counts
//! those rather than failing, because one unreadable session is not a reason to
//! refuse to list the other two hundred.
//!
//! What comes back is then narrowed: to one project, or to the sessions whose
//! display metadata has not been filled in yet and would show as untitled.

pub use crate::constants::DEFAULT_RESUME_PAGE_LIMIT;
use crate::durable_state::DurableSessionState;
use crate::latest_pointer::InitialIndexEffect;
use crate::layout::WorkspaceRoot;
use crate::store_types::SessionSummary;

/// What one pass over the stored sessions found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionSummaryScan {
    /// The sessions that read back.
    pub summaries: Vec<SessionSummary>,
    /// How many did not, and were passed over.
    pub skipped_invalid: usize,
}

/// Narrows a scan to the sessions filed under one project.
///
/// A session that names no project is dropped along with the ones that name a
/// different project: it belongs to no listing that is asking about a place.
pub fn retain_workspace(summaries: &mut Vec<SessionSummary>, workspace_root: &WorkspaceRoot) {
    summaries.retain(|summary| summary.workspace_root.as_ref() == Some(workspace_root));
}

/// Whether any of these sessions would be shown without a title of its own.
#[must_use]
pub fn any_missing_display_metadata(summaries: &[SessionSummary]) -> bool {
    summaries.iter().any(SessionSummary::needs_display_metadata)
}

/// What listing a session that is only just starting should leave behind.
///
/// A session with nothing said in it yet is not worth naming as the latest one:
/// resuming it would put the caller back where they already are, and it would
/// push the session they actually left off in out of the pointer.
#[must_use]
pub fn initial_index_effect(state: &DurableSessionState) -> InitialIndexEffect {
    if state.history.turns().is_empty() {
        InitialIndexEffect::Preserve
    } else {
        InitialIndexEffect::Maintain
    }
}

#[cfg(test)]
#[path = "summary_scan_tests.rs"]
mod tests;
