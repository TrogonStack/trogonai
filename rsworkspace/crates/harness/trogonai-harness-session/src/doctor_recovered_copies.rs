//! Recovered copies that nothing points at.
//!
//! A recovery that stops after it moved its copy into place and before it wrote the latest pointer
//! leaves a whole session no pointer names. The next recovery of the same source takes it up, but
//! until one runs the copy is only listed. `doctor` says so, and only says so: the copy is a whole
//! session a person may want, and nothing here removes or rewrites anything.
//!
//! A session is such a copy when all three hold: its name is one a recovery of a listed source
//! derives (see [`crate::layout::recovered_session_id`]), no project's pointer names it, and it
//! reads back as exactly the state a recovery of that source writes, apart from when it was
//! written and where its image files sit. A copy somebody has written to since is theirs and is
//! not reported.

use std::path::Path;

use trogonai_harness_host::FileKind;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_types::SessionId;

use crate::constants::RECOVERED_SESSION_ID_ATTEMPTS;
use crate::conversation_recovery::ConversationRecoveryBoundary;
use crate::conversation_storage::load_conversation_recovery_state;
use crate::doctor::Inspection;
use crate::durable_state::DurableSessionState;
use crate::latest_pointer::{read_latest_pointer, read_pending_latest_session_id};
use crate::layout::recovered_session_id;
use crate::log::{durable_states_equal, session_leaf};
use crate::store::{SessionStore, resolve_snapshot_locators};
use crate::store_types::ResumeOptions;

/// The recovered copies of `source_id` that no latest pointer names.
///
/// `boundary` is where the doctor's own read of the source's log found a recovery would cut it
/// back to, so the log is not scanned again to learn it. What the source recovers to is read, once,
/// only when a listed copy exists that no pointer names: a session nobody recovered costs nothing
/// here beyond looking its derived names up in the directory.
pub(crate) async fn unreferenced_copies(
    store: &SessionStore,
    conversation: &PrivateStore,
    source_id: &SessionId,
    boundary: ConversationRecoveryBoundary,
    inspection: &Inspection<'_>,
) -> Vec<SessionId> {
    let Some(sessions) = store.root().sessions() else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for attempt in 0..RECOVERED_SESSION_ID_ATTEMPTS {
        let name = recovered_session_id(source_id, attempt);
        let Ok(leaf) = session_leaf(name.as_str()) else {
            continue;
        };
        if matches!(
            sessions.handle().stat_child(&leaf).await,
            Ok(Some(stat)) if matches!(stat.kind, FileKind::Directory)
        ) {
            candidates.push(name);
        }
    }

    let mut unpointed = Vec::new();
    for name in candidates {
        let Ok(copy) = store
            .load_read_only(&name, &ResumeOptions::default(), inspection.host)
            .await
        else {
            continue;
        };
        if pointer_names(sessions, &copy).await != Some(false) {
            continue;
        }
        unpointed.push((name, copy));
    }
    if unpointed.is_empty() {
        return Vec::new();
    }

    let Ok(mut recovered) = load_conversation_recovery_state(conversation, source_id, boundary).await else {
        return Vec::new();
    };
    if resolve_snapshot_locators(recovered.history.turns_mut(), store.root().display_root(), source_id).is_err() {
        return Vec::new();
    }
    unpointed
        .into_iter()
        .filter(|(name, copy)| is_recovery_of(&recovered, name, copy))
        .map(|(name, _)| name)
        .collect()
}

/// Whether a project's latest pointer, ready or pending, names `copy`. `None` when that cannot be
/// told, which a report treats as "do not say anything".
async fn pointer_names(sessions: &PrivateStore, copy: &DurableSessionState) -> Option<bool> {
    let ready = read_latest_pointer(sessions, &copy.workspace_root).await.ok()?;
    let pending = read_pending_latest_session_id(sessions, &copy.workspace_root)
        .await
        .ok()?;
    Some(
        ready.is_some_and(|pointer| pointer.session_id == copy.id)
            || pending.is_some_and(|session_id| session_id == copy.id),
    )
}

/// Whether `copy` reads back as what a recovery of the source writes under `name`.
///
/// The same comparison a recovery makes before it takes a copy up, except for the two things it
/// has not yet done by the time `doctor` looks: the time the copy was written is the copy's own,
/// and an image's file is compared by its name rather than by the directory it sits in, because a
/// recovery moves it into the copy's directory.
fn is_recovery_of(recovered: &DurableSessionState, name: &SessionId, copy: &DurableSessionState) -> bool {
    let mut expected = recovered.clone();
    expected.id = name.clone();
    expected.updated_at = copy.updated_at;
    let mut copy = copy.clone();
    keep_image_names_only(&mut expected);
    keep_image_names_only(&mut copy);
    durable_states_equal(&copy, &expected).unwrap_or(false)
}

fn keep_image_names_only(state: &mut DurableSessionState) {
    for turn in state.history.turns_mut() {
        let Some(user) = turn.user_mut() else {
            continue;
        };
        for image in &mut user.images {
            if let Some(path) = image.snapshot_path.as_deref() {
                image.snapshot_path = Path::new(path)
                    .file_name()
                    .map(|leaf| leaf.to_string_lossy().into_owned());
            }
        }
    }
}
