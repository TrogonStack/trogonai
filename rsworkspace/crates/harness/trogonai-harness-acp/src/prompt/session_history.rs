//! The project's earlier sessions, read once per session for the
//! `search_session_history` tool and the note each turn opens with, and for
//! the review of the project notes against them.

use std::sync::Arc;

use trogonai_harness_agent::notes_review::unchecked_sessions;
use trogonai_harness_agent::project_notes::ProjectNotes;
use trogonai_harness_session::project_transcripts::{ProjectTranscript, earlier_transcripts};

use crate::prompt_seam::PromptHandles;

/// The project's earlier sessions as one session read them, with the note
/// every turn opens with, built once since neither changes while it runs.
#[derive(Debug, Clone)]
pub struct EarlierSessions {
    transcripts: Arc<[ProjectTranscript]>,
    note: Option<String>,
    /// Whether every earlier session was read, not only the ones the notes
    /// review has yet to check: a search needs them all.
    complete: bool,
}

impl EarlierSessions {
    /// These sessions and their note; `complete` when they are every earlier
    /// session, not only the ones the notes review has yet to check.
    #[must_use]
    pub fn new(transcripts: impl Into<Arc<[ProjectTranscript]>>, complete: bool) -> Self {
        let transcripts = transcripts.into();
        let note = trogonai_harness_agent::session_history::note(&transcripts);
        Self {
            transcripts,
            note,
            complete,
        }
    }
}

/// Reads the project's earlier sessions the first time a prompt needs them.
///
/// An earlier session does not change while this one runs, so they are read
/// once and kept on the session for every later turn. When nothing searches
/// them, only the ones the notes review has yet to check are read.
pub async fn read_earlier_sessions<Transport>(handles: &PromptHandles<Transport>) {
    let searched = searched(handles);
    let read = handles
        .session
        .earlier_sessions
        .borrow()
        .as_ref()
        .is_some_and(|earlier| earlier.complete || !searched);
    if read || !wanted(handles) {
        return;
    }
    let Some(store) = handles.session.store.as_ref() else {
        return;
    };
    let host = handles.host.session_host();
    let current = Some(&handles.session.session_id);
    let transcripts = match handles.workspace_root.as_ref() {
        Some(root) if !searched => {
            let notes = ProjectNotes::under(Arc::clone(&handles.host.files), root.as_path());
            unchecked_sessions(&notes, store, &host, current).await
        }
        _ => earlier_transcripts(store, &host, current, |_| false).await,
    };
    *handles.session.earlier_sessions.borrow_mut() = Some(EarlierSessions::new(transcripts, searched));
}

/// The earlier sessions this turn searches, when it searches any.
///
/// Nothing when the setting is off, when the client's own tool manifest
/// replaces the native tools, or before they were read.
#[must_use]
pub fn offered<Transport>(handles: &PromptHandles<Transport>) -> Option<Arc<[ProjectTranscript]>> {
    read(handles).map(|earlier| earlier.transcripts)
}

/// The note this turn opens with about them, when it searches any.
#[must_use]
pub fn note<Transport>(handles: &PromptHandles<Transport>) -> Option<String> {
    read(handles).and_then(|earlier| earlier.note)
}

fn read<Transport>(handles: &PromptHandles<Transport>) -> Option<EarlierSessions> {
    if !searched(handles) {
        return None;
    }
    handles.session.earlier_sessions.borrow().clone()
}

/// The earlier sessions the project notes are checked against before a new
/// session's first turn, when the `notes_review` setting asks for it.
///
/// Nothing when the notes are not kept, or before they were read.
#[must_use]
pub fn reviewed<Transport>(handles: &PromptHandles<Transport>) -> Option<Arc<[ProjectTranscript]>> {
    if !notes_reviewed(handles) {
        return None;
    }
    handles
        .session
        .earlier_sessions
        .borrow()
        .as_ref()
        .map(|earlier| Arc::clone(&earlier.transcripts))
}

/// Whether this prompt needs the earlier sessions: to search them, or to check
/// the notes against them before a new session's first turn.
///
/// A session that already has turns is never reviewed, and reading every
/// earlier session costs seconds in a project with many of them.
fn wanted<Transport>(handles: &PromptHandles<Transport>) -> bool {
    if handles.session.runtime.borrow().history_len() > 0 {
        return searched(handles);
    }
    searched(handles) || notes_reviewed(handles)
}

fn notes_reviewed<Transport>(handles: &PromptHandles<Transport>) -> bool {
    let connection = handles.connection.borrow();
    connection.notes_review && connection.project_notes && handles.workspace_root.is_some()
}

fn searched<Transport>(handles: &PromptHandles<Transport>) -> bool {
    let connection = handles.connection.borrow();
    connection.session_history && connection.host_tools_manifest.is_none()
}

#[cfg(test)]
mod tests;
