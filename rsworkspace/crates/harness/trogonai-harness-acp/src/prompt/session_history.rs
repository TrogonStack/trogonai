//! The project's earlier sessions, read once per session for the
//! `search_session_history` tool and the note each turn opens with.

use std::sync::Arc;

use trogonai_harness_session::project_transcripts::{ProjectTranscript, earlier_transcripts};

use crate::prompt_seam::PromptHandles;

/// Reads the project's earlier sessions the first time a prompt needs them.
///
/// An earlier session does not change while this one runs, so they are read
/// once and kept on the session for every later turn.
pub async fn read_earlier_sessions<Transport>(handles: &PromptHandles<Transport>) {
    if !searched(handles) || handles.session.earlier_sessions.borrow().is_some() {
        return;
    }
    let Some(store) = handles.session.store.as_ref() else {
        return;
    };
    let transcripts = earlier_transcripts(store, &handles.host.session_host(), Some(&handles.session.session_id)).await;
    *handles.session.earlier_sessions.borrow_mut() = Some(transcripts.into());
}

/// The earlier sessions this turn searches, when it searches any.
///
/// Nothing when the setting is off, when the client's own tool manifest
/// replaces the native tools, or before they were read.
#[must_use]
pub fn offered<Transport>(handles: &PromptHandles<Transport>) -> Option<Arc<[ProjectTranscript]>> {
    if !searched(handles) {
        return None;
    }
    handles.session.earlier_sessions.borrow().clone()
}

fn searched<Transport>(handles: &PromptHandles<Transport>) -> bool {
    let connection = handles.connection.borrow();
    connection.session_history && connection.host_tools_manifest.is_none()
}
