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

use std::path::Path;

use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{FileKind, PrivateDirHandle};
use trogonai_harness_images::{CaptureBudget, SnapshotDirectory};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::history::HistoryTurn;

use crate::constants::RECOVERED_SESSION_ID_ATTEMPTS;
use crate::conversation_recovery::ConversationRecoveryBoundary;
use crate::conversation_storage::load_conversation_recovery_state;
use crate::doctor::Inspection;
use crate::durable_state::DurableSessionState;
use crate::latest_pointer::{read_latest_pointer, read_pending_latest_session_id};
use crate::layout::recovered_session_id;
use crate::log::{durable_states_equal, load_authority, open_session_dir, replay_manifest_boundary, session_leaf};
use crate::log_markers::OpenMode;
use crate::own_names::fixed_leaf;
use crate::recover_copy::image_snapshot_storage_dir;
use crate::store::{IMAGE_DIR, SessionStore, resolve_snapshot_locators};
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

/// Whether `copy` reads back as what a recovery of the source writes under `name`.
///
/// The same comparison a recovery makes before it takes a copy up, except for the two things it
/// has not yet done by the time `doctor` looks: the time the copy was written is the copy's own,
/// and an image's file is judged by the bytes the copy holds rather than by its path, because a
/// recovery moves it into the copy's directory.
pub(crate) async fn is_recovery_of(
    recovered: &DurableSessionState,
    name: &SessionId,
    copy: &DurableSessionState,
    sessions: &PrivateStore,
    sessions_dir: &Path,
) -> bool {
    let mut expected = recovered.clone();
    expected.id = name.clone();
    expected.updated_at = copy.updated_at;
    let mut compared = copy.clone();
    forget_image_paths(&mut expected);
    forget_image_paths(&mut compared);
    durable_states_equal(&compared, &expected).unwrap_or(false) && images_hold(sessions, sessions_dir, copy).await
}

/// Keeps only that an image has a file, not where it is.
fn forget_image_paths(state: &mut DurableSessionState) {
    for turn in state.history.turns_mut() {
        let Some(user) = turn.user_mut() else {
            continue;
        };
        for image in &mut user.images {
            if let Some(path) = image.snapshot_path.as_mut() {
                IMAGE_DIR.clone_into(path);
            }
        }
    }
}

/// Whether every image `copy` records has, in the copy's own directory, the bytes it records.
async fn images_hold(sessions: &PrivateStore, sessions_dir: &Path, copy: &DurableSessionState) -> bool {
    let images: Vec<_> = copy
        .history
        .turns()
        .iter()
        .filter_map(HistoryTurn::user)
        .flat_map(|user| &user.images)
        .filter(|image| image.snapshot_path.is_some())
        .collect();
    if images.is_empty() {
        return true;
    }
    let Some(directory) = image_directory(sessions, sessions_dir, &copy.id).await else {
        return false;
    };
    for image in images {
        if directory
            .load_verified(image, &CaptureBudget::unbounded())
            .await
            .is_err()
        {
            return false;
        }
    }
    true
}

/// The images directory of one session, opened without creating anything.
async fn image_directory(sessions: &PrivateStore, sessions_dir: &Path, id: &SessionId) -> Option<SnapshotDirectory> {
    let session = open_session_dir(sessions.handle().as_ref(), id, OpenMode::ReadOnly)
        .await
        .ok()?;
    let images = session.open_child_dir(&fixed_leaf(IMAGE_DIR)).await.ok()??;
    Some(SnapshotDirectory::new(
        images,
        image_snapshot_storage_dir(sessions_dir, id),
    ))
}
