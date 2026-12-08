//! Telling each turn that the project's earlier sessions can be searched.
//!
//! The transcripts themselves are the session store's; the tool that searches
//! them is `search_session_history`. This is only the note that sends the
//! agent there, since an agent that is not told looks far less often.

mod constants;
use constants::{TOOL, WHAT_TO_DO};

/// The note opening a turn in a project with `earlier` sessions the tool can
/// search, or nothing when there is nothing to search.
#[must_use]
pub fn opening_note(earlier: usize) -> Option<String> {
    let (sessions, transcripts) = match earlier {
        0 => return None,
        1 => ("earlier session".to_owned(), "its full transcript is"),
        earlier => (format!("{earlier} earlier sessions"), "their full transcripts are"),
    };
    Some(format!(
        "You don't remember this project's {sessions}, but {transcripts} kept for {TOOL}. {WHAT_TO_DO}"
    ))
}

#[cfg(test)]
mod tests;
