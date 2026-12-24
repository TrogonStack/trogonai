//! Sweeping up what runs of a log that are over left behind.
//!
//! A compaction by an older runtime wrote a new log and a new watermark beside
//! the old ones, so a run that stopped partway left files naming a run nobody
//! reads any more. They are harmless, so `doctor` is what sweeps them up, while
//! it holds the commit lock.
//!
//! Nothing is removed on a guess. A leftover goes only when it names a run
//! that is not the current one, is a lone owner-only file, and reads back as
//! exactly what its name says it is: a watermark about this session and that
//! run, or a compaction that wrote the whole log out and ended where the file
//! ends.

use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_types::SessionId;

use crate::event_log::{EventIdentifier, reduce_jsonl};
use crate::log::{
    LockKind, MarkerError, Options, WritableSessionDir, commit_lock_name, entry_exists, load_current_position,
    load_open_state, marker_open_failure, open_managed_file, resolve_authority_intent, resolve_publication_intent,
    sync_dir,
};
use crate::log_markers::{
    CleanupCandidateKind, CleanupReport, DecodedWatermark, OpenMode, PUBLICATION_INTENT_FILE, WATERMARK_MAX_BYTES,
    cleanup_candidate,
};
use crate::replay::{CommitPosition, scan_commit_position};
use crate::writable::{SessionHost, SessionResumeError};

/// Removes what runs of an event log that are over left in its directory.
///
/// The commit lock being held is not a failure: somebody else is in the middle
/// of something and the leftovers will still be there afterwards. That comes
/// back as one file that would have been looked at, which is what tells a caller
/// the sweep did not happen.
///
/// Nothing is removed until the log that stands has been read back whole: a
/// leftover compaction may be the only readable copy of a session whose log is
/// damaged.
///
/// # Errors
///
/// See [`SessionResumeError`].
pub(crate) async fn sweep_event_log(
    writable: &WritableSessionDir,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<CleanupReport, SessionResumeError> {
    let dir = writable.store().handle().as_ref();
    let session_id = writable.session_id();

    options.crash_points.locking(LockKind::Commit);
    let Ok(_commit_lock) = writable
        .store()
        .lock(
            &commit_lock_name(),
            options.commit_lock_deadline,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await
    else {
        return Ok(CleanupReport {
            report_only: 1,
            ..CleanupReport::default()
        });
    };
    let marker = resolve_authority_intent(writable, options).await?;
    if entry_exists(dir, PUBLICATION_INTENT_FILE).await? {
        resolve_publication_intent(writable, options, host.tracer).await?;
    }
    let current = load_current_position(dir, session_id).await?;
    load_open_state(dir, session_id, marker.authority_id, current, host.tracer).await?;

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
                validate_orphan_watermark(dir, name.as_str(), session_id, candidate.generation).await
            }
            CleanupCandidateKind::CompactionTemp => {
                validate_orphan_temp(dir, name.as_str(), session_id, candidate.generation).await
            }
        };
        if whole.is_err() {
            report.ignored += 1;
            continue;
        }
        dir.remove_child(&name).await.map_err(MarkerError::Host)?;
        report.removed += 1;
    }
    if report.removed > 0 {
        sync_dir(dir).await?;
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
