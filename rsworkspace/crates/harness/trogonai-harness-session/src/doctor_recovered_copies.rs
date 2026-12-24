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
//! written and where its image files sit, with every image file in its own directory holding the
//! bytes that state records. A copy somebody has written to since is theirs and is not reported.
//!
//! No lock is taken on the source, so a report never makes a live session wait. A schema-v3
//! recovery holds its locks because it goes on to write; what it reads is bounded by the manifest
//! and checked against the log, so a read that races a writer fails and says nothing.

use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{FileKind, PrivateDirHandle};
use trogonai_harness_types::SessionId;

use crate::constants::RECOVERED_SESSION_ID_ATTEMPTS;
use crate::conversation_recovery::ConversationRecoveryBoundary;
use crate::conversation_storage::load_conversation_recovery_state;
use crate::doctor::Inspection;
use crate::durable_state::DurableSessionState;
use crate::latest_pointer::{read_latest_pointer, read_pending_latest_session_id};
use crate::layout::recovered_session_id;
use crate::log::{load_authority, replay_manifest_boundary, session_leaf};
use crate::recover_copy::is_recovery_of;
use crate::store::{SessionStore, resolve_snapshot_locators};
use crate::store_types::ResumeOptions;

/// Where a recovery of a source reads the state it copies.
#[derive(Clone, Copy)]
pub(crate) enum RecoverySource<'a> {
    /// A conversation log cut back to `boundary`, which is where the doctor's own read of it
    /// found a recovery would cut, so the log is not scanned again to learn it.
    Conversation {
        store: &'a PrivateStore,
        boundary: ConversationRecoveryBoundary,
    },
    /// A schema-v3 log replayed to the position its manifest records.
    SchemaV3 { dir: &'a dyn PrivateDirHandle },
}

impl RecoverySource<'_> {
    async fn recovers_to(self, source_id: &SessionId) -> Option<DurableSessionState> {
        match self {
            Self::Conversation { store, boundary } => {
                load_conversation_recovery_state(store, source_id, boundary).await.ok()
            }
            Self::SchemaV3 { dir } => {
                let authority = load_authority(dir, source_id).await.ok()?;
                replay_manifest_boundary(dir, source_id, &authority).await.ok()
            }
        }
    }
}

/// The recovered copies of `source_id` that no latest pointer names.
///
/// What the source recovers to is read, once,
/// only when a listed copy exists that no pointer names: a session nobody recovered costs nothing
/// here beyond looking its derived names up in the directory.
pub(crate) async fn unreferenced_copies(
    store: &SessionStore,
    source: RecoverySource<'_>,
    source_id: &SessionId,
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

    let Some(mut recovered) = source.recovers_to(source_id).await else {
        return Vec::new();
    };
    // A recovery refuses a source whose recorded image names are wrong, so nothing is one of it.
    if resolve_snapshot_locators(recovered.history.turns_mut(), store.root().display_root(), source_id).is_err() {
        return Vec::new();
    }
    let mut copies = Vec::new();
    for (name, copy) in unpointed {
        if is_recovery_of(&recovered, &name, &copy, sessions, store.root().display_root()).await {
            copies.push(name);
        }
    }
    copies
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
