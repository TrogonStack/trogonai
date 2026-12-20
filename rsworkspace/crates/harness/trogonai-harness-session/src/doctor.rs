//! What is wrong with the sessions already stored, said one finding at a time.
//!
//! Nothing here decides what to do about what it finds. A finding names a
//! session and what is wrong with it, and the caller that can write is the one
//! that repairs.

use crate::constants::{CANONICAL_LOG_LARGE_BYTES, STAGED_SESSION_LOCK, STAGED_SESSION_PREFIX};
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::private_state::{HostFailureError, PrivateFileLock, PrivateStore};
use trogonai_harness_host::{FileKind, LeafName, PrivateDirHandle};
use trogonai_harness_types::SessionId;

use crate::authority::{
    AuthorityError, entry_exists_relative, event_file_stat, load_authority_marker, load_authority_transition_optional,
    manifest_schema_version, open_session_file, read_optional_session_file,
};
use crate::child_store::{ManagedChildKind, Mode, SessionChildCapability};
use crate::conversation_storage::{
    AdmittedFormat, AlreadyKnown, ConversationRead, admit_session_format, has_conversation_metadata,
    inspect_conversation_state,
};
use crate::discovery::{cleanup_candidate_diagnostic, compaction_growth_diagnostic};
use crate::doctor_recovered_copies::{RecoverySource, unreferenced_copies};
use crate::latest_pointer::LATEST_SESSIONS_DIR;
use crate::layout;
use crate::loaded_writable::open_conversation_writable_session_settling;
use crate::log::{
    LockKind, MarkerError, Options, SessionLockError, SessionOpenError, inspect_commit_watermark, session_leaf,
    session_lock_name,
};
use crate::log_markers::{
    CleanupMode, CleanupReport, CommitWatermarkInspection, CommitWatermarkStatus, EVENTS_FILE, MANIFEST_FILE, OpenMode,
    PUBLICATION_INTENT_FILE,
};
use crate::projection::{MANIFEST_MAX_BYTES, Manifest, decode_manifest, is_manifest_stale};
use crate::read_boundary::ReadBoundaryError;
use crate::resume::now;
use crate::root::SessionsRoot;
use crate::store::{ReadError, SessionStore, conversation_state_for_reading};
use crate::store_types::{
    AUTOMATIC_LEGACY_MAX_BYTES, DoctorDiagnostic, DoctorInspectionOptions, DoctorInspectionResult, DoctorIssueKind,
    ResumeOptions,
};
use crate::writable::commit::CommitError;
use crate::writable::{SessionHost, SessionResumeError, cleanup::has_validated_compaction_temp, open_writable_session};

/// What one `doctor` run reads with, and what it reads through.
///
/// These two are chosen together and never separately: a run that looks at
/// compaction growth is the same run that reads a session back, through the same
/// host.
pub struct Inspection<'a> {
    /// When committed-log growth counts as compaction being overdue.
    pub options: DoctorInspectionOptions,
    /// What the run reads the world through.
    pub host: &'a SessionHost<'a>,
}

/// What a repair of one session the report named could not do.
#[derive(Debug, thiserror::Error)]
pub enum CleanupForDoctorError {
    /// The session would not be taken up for writing.
    #[error(transparent)]
    Resume(#[from] SessionResumeError),
    /// The sweep would not be written down.
    #[error(transparent)]
    Cleanup(#[from] CommitError),
}

/// Sweeps up after one session the report named as having leftovers.
///
/// A `doctor` run reads without taking anything, so the repair is a second
/// opening that does take the session. It is opened without settling a fence
/// that is still standing: finishing somebody's half-written handover is a
/// decision for whoever asked for the session itself, not for a sweep, so a
/// session in that state is refused rather than carried the rest of the way.
///
/// # Errors
///
/// See [`CleanupForDoctorError`].
pub async fn cleanup_for_doctor(
    root: &SessionsRoot,
    session_id: &SessionId,
    host: &SessionHost<'_>,
) -> Result<CleanupReport, CleanupForDoctorError> {
    let options = Options {
        resolve_authority_intent: false,
        ..Options::default()
    };
    options.crash_points.locking(LockKind::Session);
    let writable = root
        .open_writable_session_dir(session_id, options.session_lock_deadline, host)
        .await?;
    if has_conversation_metadata(writable.store())
        .await
        .map_err(SessionResumeError::Conversation)?
    {
        // The open says what it settled, so the count is of this sweep's own
        // work rather than of what another run may have done since the
        // report was taken.
        let (session, settled) =
            open_conversation_writable_session_settling(writable, now(host).as_millis(), host.entropy, host.tracer)
                .await
                .map_err(SessionResumeError::Conversation)?;
        drop(session);
        return Ok(CleanupReport {
            removed: usize::from(settled),
            ..CleanupReport::default()
        });
    }
    let mut session = open_writable_session(writable, &options, host).await?;
    Ok(session.cleanup_orphans(CleanupMode::Delete, host).await?)
}

/// Why a leftover staging directory could not be removed.
#[derive(Debug, thiserror::Error)]
pub enum StagedLeftoverError {
    /// The store cannot be written to.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// The directory's lock could not be tried.
    #[error(transparent)]
    Lock(#[from] SessionLockError),
    /// The directory would not be removed.
    #[error("the staging directory could not be removed: {0}")]
    Remove(#[from] HostFailureError),
}

/// Whether a staging directory is one no live start holds.
///
/// A start holds the staging directory's session lock from before it builds anything until it
/// publishes or gives up, and the operating system releases that lock when the run dies, so a
/// lock that can be taken is the proof that the run which made the directory is gone. Age alone
/// would remove a slow live start. A directory with no lock file in it is judged only while
/// [`STAGED_SESSION_LOCK`] is held: a start holds that from before it makes the directory until
/// it has taken the directory's lock, so holding it proves no start is between the two, and a
/// lock-less directory is one whose start died there.
async fn staging_is_unheld(sessions: &PrivateStore, name: &LeafName, host: &SessionHost<'_>) -> bool {
    let Ok(Some(_starts)) = hold_staging_starts(sessions, host).await else {
        return false;
    };
    let Ok(Some(dir)) = sessions.handle().open_child_dir(name).await else {
        return false;
    };
    match lock_now(&PrivateStore::new(dir), &session_lock_name(), host).await {
        Ok(Some(Some(_))) => true,
        // No lock file and no start between making a directory and locking it: this one's start died.
        Ok(Some(None)) => true,
        _ => false,
    }
}

/// Keeps every start out of the step between making its staging directory and locking it.
///
/// `None` means a start is in that step now. `Some(None)` means there is no such lock file, which
/// is as good as holding it: a start makes it before its staging directory, so every staging
/// directory a start made lies beside one.
async fn hold_staging_starts(
    sessions: &PrivateStore,
    host: &SessionHost<'_>,
) -> Result<Option<Option<PrivateFileLock>>, StagedLeftoverError> {
    Ok(lock_now(sessions, &session_leaf(STAGED_SESSION_LOCK)?, host).await?)
}

/// Takes a lock that is already there without waiting. `None` means somebody holds it;
/// `Some(None)` means there is no such lock file, which in a staging directory means its start
/// died before it took one.
async fn lock_now(
    store: &PrivateStore,
    name: &LeafName,
    host: &SessionHost<'_>,
) -> Result<Option<Option<PrivateFileLock>>, SessionLockError> {
    match store
        .lock_existing(name, Duration::ZERO, host.clock.as_ref(), host.timer, host.cancel)
        .await
        .map_err(SessionLockError::from)
    {
        Ok(held) => Ok(Some(held)),
        Err(SessionLockError::Busy) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Removes one staging directory the report named, if no live start holds it.
///
/// Returns whether it was removed. A directory a live run holds, one that is gone, or a name that
/// is not a staging name is left alone and answers `false`: the run that holds it may still
/// publish it.
///
/// # Errors
///
/// See [`StagedLeftoverError`].
pub async fn remove_staged_leftover(
    root: &SessionsRoot,
    name: &LeafName,
    host: &SessionHost<'_>,
) -> Result<bool, StagedLeftoverError> {
    if !name.as_str().starts_with(STAGED_SESSION_PREFIX) {
        return Ok(false);
    }
    let sessions = root.require_writable()?;
    let Some(starts) = hold_staging_starts(sessions, host).await? else {
        return Ok(false);
    };
    let Some(dir) = sessions.handle().open_child_dir(name).await? else {
        return Ok(false);
    };
    let Some(held) = lock_now(&PrivateStore::new(dir), &session_lock_name(), host).await? else {
        return Ok(false);
    };
    sessions.handle().remove_child_tree(name).await?;
    drop(held);
    drop(starts);
    // A failed sync leaves the removal possibly undone after a power cut; the next doctor run
    // finds the directory again and removes it again, so there is nothing to report.
    let _ = sessions.sync().await;
    Ok(true)
}

/// Every session in the store, and what is wrong with each.
///
/// `limit` stops the walk after that many session directories and says so, which
/// is what keeps a store with thousands of damaged sessions from producing a
/// report nobody can read.
///
/// A store with nowhere to keep sessions has nothing wrong with it: the answer
/// is an empty report rather than a refusal, because a person who has never
/// started a session is not a person with a broken one.
pub async fn inspect(
    store: &SessionStore,
    inspection: &Inspection<'_>,
    limit: Option<usize>,
) -> DoctorInspectionResult {
    let mut result = DoctorInspectionResult::default();
    let Some(sessions) = store.root().sessions() else {
        return result;
    };
    let handle = sessions.handle();
    let Ok(children) = handle.children().await else {
        return result;
    };
    for name in children {
        if name.as_str() == LATEST_SESSIONS_DIR {
            continue;
        }
        if !matches!(
            handle.stat_child(&name).await,
            Ok(Some(stat)) if matches!(stat.kind, FileKind::Directory)
        ) {
            continue;
        }
        let Ok(session_id) = SessionId::new(name.as_str()) else {
            if name.as_str().starts_with(STAGED_SESSION_PREFIX)
                && staging_is_unheld(sessions, &name, inspection.host).await
            {
                result.staged_leftovers.push(name);
            }
            continue;
        };
        if let Some(limit) = limit
            && result.inspected_count >= limit
        {
            result.truncated = true;
            break;
        }
        result.inspected_count += 1;
        match store.open_session_dir(&session_id).await {
            Ok(session_dir) => {
                inspect_session(store, &session_dir, &session_id, inspection, &mut result.diagnostics).await;
            }
            Err(error) => {
                report(
                    &mut result.diagnostics,
                    &session_id,
                    match error {
                        SessionOpenError::PathUnsafe => DoctorIssueKind::UnsafePath,
                        _ => DoctorIssueKind::CanonicalStateInvalid,
                    },
                );
            }
        }
    }
    result
}

/// What is wrong with one session directory, whatever state it is in.
///
/// This owns only the order the questions are asked in: which of the two
/// storage shapes the directory is in decides which set of checks applies, and
/// a directory in the middle of changing hands is not read at all.
///
/// Nothing here fails. Every way a read of a damaged session can go wrong is one
/// of the findings, which is the whole point: a `doctor` that stopped at the
/// first unreadable session would never reach the one after it.
pub async fn inspect_session(
    store: &SessionStore,
    session_dir: &Arc<dyn PrivateDirHandle>,
    session_id: &SessionId,
    inspection: &Inspection<'_>,
    diagnostics: &mut Vec<DoctorDiagnostic>,
) {
    match load_authority_transition_optional(session_dir.as_ref()).await {
        Err(error) => {
            report(
                diagnostics,
                session_id,
                unsafe_path_or(&error, DoctorIssueKind::InvalidAuthorityTransition),
            );
            return;
        }
        Ok(Some(_)) => {
            report(diagnostics, session_id, DoctorIssueKind::AuthorityTransitionPending);
            return;
        }
        Ok(None) => {}
    }

    // A conversation-format session keeps no authority marker, so it is
    // recognised by its metadata before the marker is asked for. Metadata that
    // reads as neither format is what resume refuses too.
    let conversation = PrivateStore::new(Arc::clone(session_dir));
    match admit_session_format(&conversation).await {
        AdmittedFormat::Conversation(manifest) => {
            inspect_conversation_session(store, &conversation, manifest, session_id, inspection, diagnostics).await;
            return;
        }
        AdmittedFormat::Unreadable(error) => {
            report(diagnostics, session_id, read_back_issue(&ReadError::from(error), false));
            return;
        }
        AdmittedFormat::Legacy => {}
    }

    let marker = match load_authority_marker(session_dir.as_ref()).await {
        Ok(marker) => marker,
        Err(error) => {
            report(
                diagnostics,
                session_id,
                unsafe_path_or(&error, DoctorIssueKind::InvalidAuthority),
            );
            return;
        }
    };
    let Some(marker) = marker else {
        inspect_authority_less_session(store, session_dir, session_id, diagnostics).await;
        return;
    };
    if marker.session_id != *session_id {
        report(diagnostics, session_id, DoctorIssueKind::InvalidAuthority);
        return;
    }

    inspect_schema_v3_session(store, session_dir, session_id, inspection, diagnostics).await;
}

/// What is wrong with a session written in the conversation format.
///
/// The log is the session, so the questions are whether it can be read back
/// and whether it ends where a writer left it. A log that ends in a torn frame
/// or a turn nobody closed, or an import that stopped part way, is what the
/// next writable open settles, so it is reported as something to sweep.
///
/// `manifest` is the `session.json` text that told the caller this is a
/// conversation session. The read takes it, and the log's stat, from here
/// instead of asking the directory a second time.
async fn inspect_conversation_session(
    store: &SessionStore,
    conversation: &PrivateStore,
    manifest: String,
    session_id: &SessionId,
    inspection: &Inspection<'_>,
    diagnostics: &mut Vec<DoctorDiagnostic>,
) {
    let session_dir = conversation.handle();
    let event_stat = match event_file_stat(session_dir.as_ref(), EVENTS_FILE).await {
        Ok(stat) => stat,
        Err(error) => {
            report(
                diagnostics,
                session_id,
                unsafe_path_or(&error, DoctorIssueKind::CanonicalStateInvalid),
            );
            return;
        }
    };
    if event_stat.size >= CANONICAL_LOG_LARGE_BYTES {
        diagnostics.push(
            DoctorDiagnostic::new(session_id.clone(), DoctorIssueKind::CanonicalLogLarge).with_bytes(event_stat.size),
        );
        return;
    }

    inspect_managed_children(store, session_dir, session_id, diagnostics).await;

    let state = match inspect_conversation_state(conversation, session_id, AlreadyKnown::of(manifest, event_stat)).await
    {
        Ok(ConversationRead::Unsettled(boundary)) => {
            report(diagnostics, session_id, DoctorIssueKind::CleanupCandidate);
            if let Some(boundary) = boundary {
                let source = RecoverySource::Conversation {
                    store: conversation,
                    boundary,
                };
                for copy in unreferenced_copies(store, source, session_id, inspection).await {
                    report(diagnostics, &copy, DoctorIssueKind::RecoveredCopyUnreferenced);
                }
            }
            return;
        }
        Ok(ConversationRead::State(state)) => Some(*state),
        Ok(ConversationRead::Absent) => None,
        Err(error) => {
            report(diagnostics, session_id, read_back_issue(&error.into(), false));
            return;
        }
    };
    if let Err(error) = conversation_state_for_reading(state, store.root().display_root(), session_id) {
        report(diagnostics, session_id, read_back_issue(&error, false));
    }
}

/// What is wrong with a session directory that names no owner.
///
/// There are three of these, and telling them apart is the whole job: a
/// creation that was interrupted before its marker was written, a snapshot from
/// before event logs that is too large to migrate on the way past, and a
/// directory that has simply lost the record of who owns it.
async fn inspect_authority_less_session(
    store: &SessionStore,
    session_dir: &Arc<dyn PrivateDirHandle>,
    session_id: &SessionId,
    diagnostics: &mut Vec<DoctorDiagnostic>,
) {
    let manifest_bytes = match read_optional_session_file(session_dir.as_ref(), MANIFEST_FILE, MANIFEST_MAX_BYTES).await
    {
        Ok(bytes) => bytes,
        Err(error) => {
            report(
                diagnostics,
                session_id,
                unsafe_path_or(&error, DoctorIssueKind::CanonicalStateInvalid),
            );
            return;
        }
    };

    let Some(bytes) = manifest_bytes else {
        let has_prepared_log = entry_exists_relative(session_dir.as_ref(), EVENTS_FILE)
            .await
            .unwrap_or(false);
        report(
            diagnostics,
            session_id,
            if has_prepared_log {
                DoctorIssueKind::AuthorityLessCreationOrphan
            } else {
                DoctorIssueKind::MissingAuthority
            },
        );
        return;
    };

    let Ok(schema_version) = manifest_schema_version(&bytes) else {
        report(diagnostics, session_id, DoctorIssueKind::MissingAuthority);
        return;
    };
    if schema_version == 3 {
        let Some(manifest) = manifest_of(&bytes) else {
            report(diagnostics, session_id, DoctorIssueKind::MissingAuthority);
            return;
        };
        report(
            diagnostics,
            session_id,
            if manifest.id == *session_id {
                DoctorIssueKind::AuthorityLessCreationOrphan
            } else {
                DoctorIssueKind::MissingAuthority
            },
        );
        return;
    }

    match open_session_file(session_dir.as_ref(), MANIFEST_FILE, OpenMode::ReadOnly).await {
        Ok(Some(file)) => match file.stat().await {
            Ok(stat) if stat.size > AUTOMATIC_LEGACY_MAX_BYTES => {
                diagnostics.push(
                    DoctorDiagnostic::new(session_id.clone(), DoctorIssueKind::OversizedLegacySnapshot)
                        .with_bytes(stat.size),
                );
            }
            Ok(_) => {}
            Err(_) => {
                report(diagnostics, session_id, DoctorIssueKind::CanonicalStateInvalid);
                return;
            }
        },
        Ok(None) => {}
        Err(error) => {
            report(
                diagnostics,
                session_id,
                unsafe_path_or(&error, DoctorIssueKind::CanonicalStateInvalid),
            );
            return;
        }
    }

    inspect_managed_children(store, session_dir, session_id, diagnostics).await;
}

/// What is wrong with a session directory that names its owner.
///
/// The order is not arbitrary. The projection is checked before the log because
/// a manifest that does not decode says nothing about the log it describes; the
/// log's size is checked before its watermark because a log nobody should read
/// is not a log whose watermark means anything; and the session is read back
/// last, because a read is the most expensive question and every cheaper one
/// that failed has already been reported.
async fn inspect_schema_v3_session(
    store: &SessionStore,
    session_dir: &Arc<dyn PrivateDirHandle>,
    session_id: &SessionId,
    inspection: &Inspection<'_>,
    diagnostics: &mut Vec<DoctorDiagnostic>,
) {
    let manifest_bytes = match read_optional_session_file(session_dir.as_ref(), MANIFEST_FILE, MANIFEST_MAX_BYTES).await
    {
        Ok(bytes) => bytes,
        Err(error) => {
            report(
                diagnostics,
                session_id,
                unsafe_path_or(&error, DoctorIssueKind::CanonicalStateInvalid),
            );
            return;
        }
    };
    let manifest = match manifest_bytes {
        None => {
            report(diagnostics, session_id, DoctorIssueKind::ProjectionMissing);
            None
        }
        Some(bytes) => {
            let Some(manifest) = manifest_of(&bytes) else {
                report(diagnostics, session_id, DoctorIssueKind::ProjectionInvalid);
                return;
            };
            Some(manifest)
        }
    };

    let event_stat = match event_file_stat(session_dir.as_ref(), EVENTS_FILE).await {
        Ok(stat) => stat,
        Err(error) => {
            report(
                diagnostics,
                session_id,
                unsafe_path_or(&error, DoctorIssueKind::CanonicalStateInvalid),
            );
            return;
        }
    };
    if event_stat.size >= CANONICAL_LOG_LARGE_BYTES {
        diagnostics.push(
            DoctorDiagnostic::new(session_id.clone(), DoctorIssueKind::CanonicalLogLarge).with_bytes(event_stat.size),
        );
        return;
    }

    let watermark = match inspect_commit_watermark(session_dir.as_ref(), session_id).await {
        Ok(watermark) => watermark,
        Err(error) => {
            report(
                diagnostics,
                session_id,
                marker_unsafe_path_or(&error, DoctorIssueKind::CanonicalStateInvalid),
            );
            return;
        }
    };
    let Some(committed_position) = believed_position(watermark) else {
        report(
            diagnostics,
            session_id,
            match watermark.status {
                CommitWatermarkStatus::Missing => DoctorIssueKind::CommitWatermarkMissing,
                CommitWatermarkStatus::Mismatched => DoctorIssueKind::CommitWatermarkMismatched,
                CommitWatermarkStatus::Valid | CommitWatermarkStatus::Invalid => {
                    DoctorIssueKind::CommitWatermarkInvalid
                }
            },
        );
        let source = RecoverySource::SchemaV3 {
            dir: session_dir.as_ref(),
        };
        for copy in unreferenced_copies(store, source, session_id, inspection).await {
            report(diagnostics, &copy, DoctorIssueKind::RecoveredCopyUnreferenced);
        }
        return;
    };

    let has_failed_compaction = match has_validated_compaction_temp(session_dir.as_ref(), session_id).await {
        Ok(answer) => answer,
        Err(error) => {
            report(
                diagnostics,
                session_id,
                marker_unsafe_path_or(&error, DoctorIssueKind::CanonicalStateInvalid),
            );
            return;
        }
    };

    if let Some(manifest) = &manifest {
        if let Some(growth) = compaction_growth_diagnostic(
            session_id,
            manifest,
            &committed_position,
            has_failed_compaction,
            inspection.options,
        ) {
            diagnostics.push(growth);
        }
        if is_manifest_stale(manifest, &event_stat) {
            report(diagnostics, session_id, DoctorIssueKind::ProjectionStale);
        }
        let Ok(names) = session_dir.children().await else {
            report(diagnostics, session_id, DoctorIssueKind::CanonicalStateInvalid);
            return;
        };
        if let Some(leftover) = cleanup_candidate_diagnostic(
            session_id,
            manifest,
            names.iter().map(trogonai_harness_host::LeafName::as_str),
        ) {
            diagnostics.push(leftover);
        }
    }

    inspect_managed_children(store, session_dir, session_id, diagnostics).await;

    let has_commit_intent = match entry_exists_relative(session_dir.as_ref(), PUBLICATION_INTENT_FILE).await {
        Ok(answer) => answer,
        Err(error) => {
            report(
                diagnostics,
                session_id,
                unsafe_path_or(&error, DoctorIssueKind::InvalidCommitIntent),
            );
            return;
        }
    };

    if let Err(error) = store
        .load_read_only(session_id, &ResumeOptions::default(), inspection.host)
        .await
    {
        report(diagnostics, session_id, read_back_issue(&error, has_commit_intent));
    }
}

/// Whether everything a session filed beside its log is still readable.
///
/// Every branch is walked even when the session never used it, because a branch
/// holding something the runtime did not file is exactly what a person wants told, and an
/// empty branch reads as empty rather than as missing.
async fn inspect_managed_children(
    store: &SessionStore,
    session_dir: &Arc<dyn PrivateDirHandle>,
    session_id: &SessionId,
    diagnostics: &mut Vec<DoctorDiagnostic>,
) {
    let display_path = layout::session_dir(store.root().display_root(), session_id);
    let capability =
        SessionChildCapability::init(Arc::clone(session_dir), display_path.to_string_lossy(), Mode::ReadOnly).await;
    let Ok(mut capability) = capability else {
        report(diagnostics, session_id, DoctorIssueKind::UnsafePath);
        return;
    };
    for kind in [
        ManagedChildKind::CommandArtifacts,
        ManagedChildKind::BrowserArtifacts,
        ManagedChildKind::ToolResults,
        ManagedChildKind::SubagentControl,
    ] {
        if capability.iterate(kind).await.is_err() {
            report(diagnostics, session_id, DoctorIssueKind::UnsafePath);
            return;
        }
    }
}

/// The manifest those bytes hold, or nothing when they hold something else.
fn manifest_of(bytes: &[u8]) -> Option<Manifest> {
    let text = std::str::from_utf8(bytes).ok()?;
    decode_manifest(text).ok()
}

/// Where the log stands, when the watermark saying so can be believed.
const fn believed_position(watermark: CommitWatermarkInspection) -> Option<crate::replay::CommitPosition> {
    match watermark.status {
        CommitWatermarkStatus::Valid => watermark.position,
        _ => None,
    }
}

/// Records one finding that is not about a size.
fn report(diagnostics: &mut Vec<DoctorDiagnostic>, session_id: &SessionId, kind: DoctorIssueKind) {
    diagnostics.push(DoctorDiagnostic::new(session_id.clone(), kind));
}

/// A name that led somewhere it should not have is that, whatever was being read.
const fn unsafe_path_or(error: &AuthorityError, otherwise: DoctorIssueKind) -> DoctorIssueKind {
    match error {
        AuthorityError::PathUnsafe => DoctorIssueKind::UnsafePath,
        _ => otherwise,
    }
}

/// The same, for the markers written beside a log.
const fn marker_unsafe_path_or(error: &MarkerError, otherwise: DoctorIssueKind) -> DoctorIssueKind {
    match error {
        MarkerError::PathUnsafe => DoctorIssueKind::UnsafePath,
        _ => otherwise,
    }
}

/// What a session that would not read back says about itself.
///
/// A directory that announced a commit is the one case where being unable to
/// read is not damage: the run that announced it may still be committing, and
/// what a person should do about that is wait rather than repair.
fn read_back_issue(error: &ReadError, has_commit_intent: bool) -> DoctorIssueKind {
    if has_commit_intent {
        return if mid_commit(error) {
            DoctorIssueKind::CommitIntentPending
        } else {
            DoctorIssueKind::InvalidCommitIntent
        };
    }
    if read_path_unsafe(error) {
        return DoctorIssueKind::UnsafePath;
    }
    DoctorIssueKind::CanonicalStateInvalid
}

/// Whether the read failed because another run holds the commit boundary.
fn mid_commit(error: &ReadError) -> bool {
    matches!(
        error,
        ReadError::Boundary(ReadBoundaryError::Marker(MarkerError::CommitBoundaryUnavailable))
    )
}

/// Whether the read failed on a name that led out of the session's directory.
fn read_path_unsafe(error: &ReadError) -> bool {
    match error {
        ReadError::Open(SessionOpenError::PathUnsafe)
        | ReadError::Authority(AuthorityError::PathUnsafe)
        | ReadError::Boundary(ReadBoundaryError::Open(SessionOpenError::PathUnsafe)) => true,
        ReadError::Boundary(ReadBoundaryError::Marker(marker)) => {
            matches!(marker, MarkerError::PathUnsafe)
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "doctor_tests.rs"]
mod tests;
