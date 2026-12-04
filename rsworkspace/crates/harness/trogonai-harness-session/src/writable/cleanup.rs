//! Sweeping up what runs of a log that are over left behind.
//!
//! A compaction writes a new log and a new watermark beside the old ones, so a
//! run that stops partway leaves files naming a run nobody reads any more.
//! They are harmless and they accumulate, so a session sweeps them up while it
//! holds the commit lock.
//!
//! Nothing is removed on a guess. A leftover goes only when it names a run
//! that is not the current one, is a lone owner-only file, and reads back as
//! exactly what its name says it is: a watermark about this session and that
//! run, or a compaction that wrote the whole log out and ended where the file
//! ends.

use std::sync::Arc;

use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_types::SessionId;

use crate::event_log::{EventIdentifier, reduce_jsonl};
use crate::log::{
    LockKind, MarkerError, Options, commit_lock_name, entry_exists, load_authority, load_current_position,
    marker_open_failure, open_managed_file, sync_dir,
};
use crate::log_markers::{
    AUTHORITY_INTENT_FILE, CleanupCandidateKind, CleanupMode, CleanupReport, DecodedWatermark, OpenMode,
    PUBLICATION_INTENT_FILE, WATERMARK_MAX_BYTES, cleanup_candidate,
};
use crate::replay::{CommitPosition, scan_commit_position};
use crate::writable::commit::{CommitError, confirm_writable_namespace};
use crate::writable::{SessionHost, WritableSession};

impl WritableSession {
    /// Removes what runs of this log that are over left in its directory.
    ///
    /// A directory that cannot be swept right now is not a failure: the commit
    /// lock being held, or a commit half-published, means somebody else is in
    /// the middle of something and the leftovers will still be there
    /// afterwards. Both come back as one file that would have been looked at,
    /// which is what tells a caller the sweep did not happen.
    ///
    /// # Errors
    ///
    /// See [`CommitError`].
    pub async fn cleanup_orphans(
        &mut self,
        mode: CleanupMode,
        host: &SessionHost<'_>,
    ) -> Result<CleanupReport, CommitError> {
        let options = Options::default();
        confirm_writable_namespace(self, &options, host).await?;
        cleanup_orphans_impl(self, mode, &options, host).await
    }
}

async fn cleanup_orphans_impl(
    session: &mut WritableSession,
    mode: CleanupMode,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<CleanupReport, CommitError> {
    let held_off = CleanupReport {
        report_only: 1,
        ..CleanupReport::default()
    };

    let store = session.log.store().clone();
    let dir = Arc::clone(store.handle());
    let session_id = session.log.session_id().clone();

    options.crash_points.locking(LockKind::Commit);
    let Ok(_commit_lock) = store
        .lock(
            &commit_lock_name(),
            options.commit_lock_deadline,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await
    else {
        return Ok(held_off);
    };
    if entry_exists(dir.as_ref(), AUTHORITY_INTENT_FILE).await?
        || entry_exists(dir.as_ref(), PUBLICATION_INTENT_FILE).await?
    {
        return Ok(held_off);
    }
    load_authority(dir.as_ref(), &session_id).await?;
    let current = load_current_position(dir.as_ref(), &session_id).await?;
    sync_dir(dir.as_ref()).await?;

    let mut report = CleanupReport::default();
    for name in dir.children().await.map_err(MarkerError::Host)? {
        let Some(candidate) = cleanup_candidate(name.as_str()) else {
            continue;
        };
        if candidate.generation == current.log_generation {
            report.ignored += 1;
            continue;
        }
        let lone = matches!(
            dir.stat_child(&name).await,
            Ok(Some(stat)) if stat.is_private_file()
        );
        if !lone {
            report.ignored += 1;
            continue;
        }
        let whole = match candidate.kind {
            CleanupCandidateKind::Watermark => {
                validate_orphan_watermark(dir.as_ref(), name.as_str(), &session_id, candidate.generation).await
            }
            CleanupCandidateKind::CompactionTemp => {
                validate_orphan_temp(dir.as_ref(), name.as_str(), &session_id, candidate.generation).await
            }
        };
        if whole.is_err() {
            report.ignored += 1;
            continue;
        }
        if mode == CleanupMode::ReportOnly {
            report.report_only += 1;
            continue;
        }
        dir.remove_child(&name).await.map_err(MarkerError::Host)?;
        report.removed += 1;
    }
    if report.removed > 0 {
        sync_dir(dir.as_ref()).await?;
    }
    Ok(report)
}

/// Whether the directory holds a compaction that wrote the whole log out.
///
/// This is what tells a compaction that can still be picked up apart from one
/// that has to be started again.
///
/// # Errors
///
/// Returns [`MarkerError`] when the directory itself will not say what it
/// holds. A file that will not read back is not an error, it is a compaction
/// that cannot be picked up.
pub async fn has_validated_compaction_temp(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<bool, MarkerError> {
    for name in dir.children().await.map_err(MarkerError::Host)? {
        let Some(candidate) = cleanup_candidate(name.as_str()) else {
            continue;
        };
        if candidate.kind != CleanupCandidateKind::CompactionTemp {
            continue;
        }
        if validate_orphan_temp(dir, name.as_str(), session_id, candidate.generation)
            .await
            .is_ok()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn validate_orphan_watermark(
    dir: &dyn PrivateDirHandle,
    name: &str,
    session_id: &SessionId,
    generation: EventIdentifier,
) -> Result<(), MarkerError> {
    let file = open_managed_file(dir, name, OpenMode::ReadOnly)
        .await
        .map_err(marker_open_failure)?;
    let bytes = file.read_all(WATERMARK_MAX_BYTES).await.map_err(MarkerError::Host)?;
    DecodedWatermark::position_for(&bytes, session_id, generation).map_err(|_| MarkerError::InvalidFormat)?;
    Ok(())
}

async fn validate_orphan_temp(
    dir: &dyn PrivateDirHandle,
    name: &str,
    session_id: &SessionId,
    generation: EventIdentifier,
) -> Result<(), MarkerError> {
    let file = open_managed_file(dir, name, OpenMode::ReadOnly)
        .await
        .map_err(marker_open_failure)?;
    let length = file.stat().await.map_err(MarkerError::Host)?.size;
    let wanted = usize::try_from(length).map_err(|_| MarkerError::InvalidFormat)?;
    let bytes = file.read_range(0, wanted).await.map_err(MarkerError::Host)?;
    let source = String::from_utf8(bytes).map_err(|_| MarkerError::InvalidFormat)?;

    let reduction = reduce_jsonl(&source, None).map_err(|_| MarkerError::InvalidFormat)?;
    let through = reduction.through.ok_or(MarkerError::InvalidFormat)?;
    let ends_where_the_file_does =
        reduction.truncate_from.is_none() && reduction.bytes_consumed == length && through.byte_offset == length;
    if !ends_where_the_file_does || through.log_generation != generation || reduction.state.id != *session_id {
        return Err(MarkerError::InvalidFormat);
    }
    scan_commit_position(
        &source,
        CommitPosition {
            log_generation: generation,
            through_seq: through.seq,
            through_event_id: through.event_id,
            through_event_log_bytes: std::num::NonZeroU64::new(length).ok_or(MarkerError::InvalidFormat)?,
        },
    )
    .map_err(|_| MarkerError::InvalidFormat)?;
    Ok(())
}
