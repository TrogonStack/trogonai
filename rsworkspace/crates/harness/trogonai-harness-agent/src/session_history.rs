//! Showing each turn what the user asked in the project's earlier sessions.
//!
//! The transcripts themselves are the session store's; the tool that searches
//! them is `search_session_history`. The note carries the listing of what was
//! asked and sends the agent to the tool for the rest, since an agent that is
//! not shown or told looks far less often.

use trogonai_harness_session::project_transcripts::ProjectTranscript;

mod constants;
use constants::{TOOL, WHAT_TO_DO};

/// The note opening each turn of a project with these earlier sessions, or
/// nothing when there are none.
#[must_use]
pub fn note(transcripts: &[ProjectTranscript]) -> Option<String> {
    trogonai_harness_tools::session_history::listing(transcripts)
        .and_then(|listing| opening_note(transcripts.len(), &listing))
}

/// The note for `earlier` sessions the tool can search, carrying `listing`,
/// what the user asked in each, so the agent sees it without a call.
fn opening_note(earlier: usize, listing: &str) -> Option<String> {
    let (sessions, transcripts) = match earlier {
        0 => return None,
        1 => ("earlier session".to_owned(), "its full transcript is"),
        earlier => (format!("{earlier} earlier sessions"), "their full transcripts are"),
    };
    Some(format!(
        "You don't remember this project's {sessions}, but {transcripts} kept for {TOOL}. {WHAT_TO_DO}\n\n{listing}"
    ))
}

#[cfg(test)]
mod tests;
