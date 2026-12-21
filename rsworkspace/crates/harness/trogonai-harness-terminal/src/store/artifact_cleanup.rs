//! Recognizing which sessions a branch's file names belong to, and clearing
//! out one session's leftover files after a recovery gives up on it.

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the store that runs, a later slice, is the only caller that \
                  recovers a profile's sessions and cleans up the artifacts \
                  of ones that never finished starting; this module-scoped \
                  expectation stays fulfilled as long as both functions here \
                  are still uncalled, so it must come out in the same change \
                  that wires the store's recovery path to them, not be \
                  trimmed item by item"
    )
)]

use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_types::SessionId;

use super::naming::terminal_id_from_artifact_name;

/// The distinct session ids named among `names`, in the order each was first
/// seen.
///
/// A name that is not one of the shapes [`terminal_id_from_artifact_name`]
/// recognizes contributes nothing.
pub(crate) fn collect_artifact_ids(names: &[ManagedName]) -> Vec<SessionId> {
    let mut ids: Vec<SessionId> = Vec::new();
    for name in names {
        let Some(id) = terminal_id_from_artifact_name(name.as_str()) else {
            continue;
        };
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// Deletes every artifact `session_id` left in `state`'s
/// [`ManagedChildKind::TerminalState`] branch, and, when `proofs` is given,
/// in its [`ManagedChildKind::TerminalProofs`] branch too.
///
/// Best-effort: a branch that cannot be listed is left alone, and a file that
/// cannot be deleted for any reason other than already being gone is left in
/// place. Neither is reported back; this is recovery cleanup for artifacts a
/// session never finished starting, not a caller-visible operation.
pub(crate) async fn cleanup_session_artifacts(
    state: &mut SessionChildCapability,
    proofs: Option<&mut SessionChildCapability>,
    session_id: &SessionId,
) {
    cleanup_session_artifacts_in(state, ManagedChildKind::TerminalState, session_id).await;
    if let Some(capability) = proofs {
        cleanup_session_artifacts_in(capability, ManagedChildKind::TerminalProofs, session_id).await;
    }
}

async fn cleanup_session_artifacts_in(
    capability: &mut SessionChildCapability,
    kind: ManagedChildKind,
    session_id: &SessionId,
) {
    let Ok(names) = capability.iterate(kind).await else {
        return;
    };
    for name in names {
        let Some(id) = terminal_id_from_artifact_name(name.as_str()) else {
            continue;
        };
        if id != *session_id {
            continue;
        }
        let _ = capability.delete(kind, &name).await;
    }
}

#[cfg(test)]
mod tests;
