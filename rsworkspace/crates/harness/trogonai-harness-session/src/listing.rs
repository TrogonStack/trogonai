//! Every session on this machine, read into something a person can page through.
//!
//! Nothing here refuses a listing because one session would not read. A
//! directory of sessions is written by runs that are still going and by the runtime
//! versions that are not this one, so some of what is in it is half written or
//! not a session at all. Those are counted and passed over, and the count is
//! handed back with the page: a listing that came up short says so.

use crate::constants::INDEX_REBUILD_WAIT;
pub use crate::constants::SESSION_LIST_MAX_LIMIT;
use crate::constants::SOURCE_FILES;
use crate::constants::SYNCHRONOUS_DISPLAY_METADATA_REPLAY_MAX_BYTES;
use std::collections::HashSet;
use std::num::NonZeroUsize;

use trogonai_harness_host::private_state::{FileKind, LeafName, LockError, PrivateStore, Stat};
use trogonai_harness_types::id::SessionId;

use crate::authority::open_session_file;
use crate::child_store::{Mode as ChildMode, SessionChildCapability};
use crate::discovery::{
    DiscoveryEvent, DiscoveryMode, DiscoveryOutcome, classify_read_only_candidate, log_discovery, log_discovery_error,
};
use crate::display_metadata::DisplayMetadata;
use crate::history_page::{LoadHistoryPageError, cut_history_page};
use crate::latest_pointer::{LATEST_SESSIONS_DIR, LATEST_SESSIONS_LOCK_FILE};
use crate::layout::{self, SESSION_JSON_FILE, WorkspaceRoot};
use crate::log::SessionOpenError;
use crate::log_markers::{EVENTS_FILE, OpenMode};
use crate::store::{ReadError, SessionStore};
use crate::store_types::{
    DiscoveryCause, HistoryPage, ResumableSessionContinuation, ResumableSessionPage, ResumeOptions, SessionListPage,
    SessionListScope, SessionSummary,
};
use crate::summary_index::{self, MigrationCandidatePage, MigrationCursor, PageOptions, SessionIndex};
use crate::summary_scan::{SessionSummaryScan, any_missing_display_metadata, retain_workspace};
use crate::writable::SessionHost;

/// A page of no sessions, or of more than one page holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a number of sessions a page may hold")]
pub struct InvalidSessionListLimitError;

/// The former name of [`InvalidSessionListLimitError`].
pub type InvalidSessionListLimit = InvalidSessionListLimitError;

/// There is no session to hand back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NoLatestSessionError {
    /// Nothing is stored.
    #[error("no session has been saved")]
    NoneSaved,
    /// Something is stored, and none of it read back.
    #[error("no saved session could be read")]
    NoneReadable,
}

/// The former name of [`NoLatestSessionError`].
pub type NoLatestSession = NoLatestSessionError;

/// Every readable session, newest first.
pub async fn list(store: &SessionStore, host: &SessionHost<'_>) -> Vec<SessionSummary> {
    scan(store, DiscoveryMode::ReadOnlyList, host).await.summaries
}

/// Every readable session filed under the project the runtime was started in.
pub async fn list_for_workspace(store: &SessionStore, host: &SessionHost<'_>) -> Vec<SessionSummary> {
    let mut summaries = list(store, host).await;
    retain_workspace(&mut summaries, store.workspace_root());
    summaries
}

/// One page of this project's sessions, newest first.
///
/// # Errors
///
/// Returns [`InvalidSessionListLimitError`] for a page of no sessions or of more than
/// [`SESSION_LIST_MAX_LIMIT`].
pub async fn list_workspace_page(
    store: &SessionStore,
    continuation: Option<ResumableSessionContinuation>,
    limit: usize,
    host: &SessionHost<'_>,
) -> Result<SessionListPage, InvalidSessionListLimitError> {
    list_page(store, SessionListScope::CurrentWorkspace, continuation, limit, host).await
}

/// One page of a session listing, newest first.
///
/// The index is read first and used only when what comes back would show every
/// session it holds with a title. An index that has not caught up with the
/// display metadata would page through sessions all named the same thing, and a
/// person cannot pick one out of that.
///
/// Rows read off the disk because the index never heard of them are taken as a
/// walk would read them, so they do not send the listing back to a walk.
///
/// # Errors
///
/// Returns [`InvalidSessionListLimitError`] for a page of no sessions or of more than
/// [`SESSION_LIST_MAX_LIMIT`].
pub async fn list_page(
    store: &SessionStore,
    scope: SessionListScope,
    continuation: Option<ResumableSessionContinuation>,
    limit: usize,
    host: &SessionHost<'_>,
) -> Result<SessionListPage, InvalidSessionListLimitError> {
    let options = page_options(store, scope, continuation, limit)?;
    list_page_with(store, &options, host).await
}

/// One page of the sessions there is something to resume in, newest first.
///
/// This is the listing a person reads: a session that was opened and left
/// without a turn, checkpoint, subagent or name is left out, the same way the
/// resume picker leaves it out. Paging counts only the sessions it keeps.
///
/// # Errors
///
/// Returns [`InvalidSessionListLimitError`] for a page of no sessions or of more than
/// [`SESSION_LIST_MAX_LIMIT`].
pub async fn list_resumable_sessions_page(
    store: &SessionStore,
    scope: SessionListScope,
    continuation: Option<ResumableSessionContinuation>,
    limit: usize,
    host: &SessionHost<'_>,
) -> Result<SessionListPage, InvalidSessionListLimitError> {
    let options = page_options(store, scope, continuation, limit)?.only_resumable();
    list_page_with(store, &options, host).await
}

async fn list_page_with(
    store: &SessionStore,
    options: &PageOptions,
    host: &SessionHost<'_>,
) -> Result<SessionListPage, InvalidSessionListLimitError> {
    if let Some(sessions) = store.root().sessions()
        && let Ok(index) = summary_index::read_index(sessions).await
        && let Some(reconciled) = reconcile_index(store, sessions, index, DiscoveryMode::ReadOnlyList, host).await
    {
        let mut page = summary_index::session_list_page(&reconciled.summaries, options);
        if !page
            .summaries
            .iter()
            .any(|summary| reconciled.is_indexed(summary) && summary.needs_display_metadata())
        {
            page.skipped_invalid = reconciled.skipped_invalid;
            return Ok(page);
        }
    }

    let scan = scan(store, DiscoveryMode::ReadOnlyList, host).await;
    let mut page = summary_index::session_list_page(&scan.summaries, options);
    page.skipped_invalid = scan.skipped_invalid;
    Ok(page)
}

/// One page of the sessions there is something to resume in.
///
/// # Errors
///
/// Returns [`InvalidSessionListLimitError`] for a page of no sessions or of more than
/// [`SESSION_LIST_MAX_LIMIT`].
pub async fn list_resumable_page(
    store: &SessionStore,
    scope: SessionListScope,
    continuation: Option<ResumableSessionContinuation>,
    active_id: Option<SessionId>,
    host: &SessionHost<'_>,
) -> Result<ResumableSessionPage, InvalidSessionListLimitError> {
    list_resumable_search_page(store, scope, continuation, active_id, "", host).await
}

/// One page of the sessions there is something to resume in that match a search.
///
/// The search covers every saved session in scope, and the page says there are
/// more only while another match follows.
///
/// # Errors
///
/// Returns [`InvalidSessionListLimitError`] for a page of no sessions or of more than
/// [`SESSION_LIST_MAX_LIMIT`].
pub async fn list_resumable_search_page(
    store: &SessionStore,
    scope: SessionListScope,
    continuation: Option<ResumableSessionContinuation>,
    active_id: Option<SessionId>,
    query: &str,
    host: &SessionHost<'_>,
) -> Result<ResumableSessionPage, InvalidSessionListLimitError> {
    let mut options = page_options(store, scope, continuation, store.resume_page_limit())?
        .only_resumable()
        .matching(query);
    if let Some(active_id) = active_id {
        options = options.excluding(active_id);
    }
    let writable = store.root().mode() == OpenMode::Writable;
    let indexed = match indexed_resumable_page(store, &options, host).await {
        Some(found) if found.agreement == IndexAgreement::Agrees || !writable => return Ok(found.page),
        other => other,
    };
    if writable && let Some(page) = backfill_resumable_page(store, &options, host).await {
        return Ok(page);
    }
    if let Some(found) = indexed {
        return Ok(found.page);
    }

    let scan = scan(store, DiscoveryMode::ReadOnlyList, host).await;
    Ok(summary_index::resumable_page(&scan.summaries, &options))
}

/// Every session on this machine that a subagent could be controlled through.
///
/// A subagent's control session is an ordinary session, so this is the same
/// walk a listing does, asked only for which sessions there are.
pub async fn subagent_control_candidates(store: &SessionStore, host: &SessionHost<'_>) -> Vec<SessionId> {
    scan(store, DiscoveryMode::ReadOnlyList, host)
        .await
        .summaries
        .into_iter()
        .map(|summary| summary.id)
        .collect()
}

/// One page of the sessions a relationship migration still has to look at.
///
/// The page comes from a snapshot taken once and walked over many calls, so a
/// migration that runs in pieces does not start over each time. A store that
/// may write takes that snapshot when there is none to walk; a read-only one
/// answers from whatever snapshot is already there, because taking one is a
/// write. An index that names at most one session, with no snapshot taken yet,
/// is walked where it is, with no lock and no copy: that is every fresh
/// profile, whose one session is the one asking.
///
/// What comes back never establishes that a session owns anything. It says only
/// which sessions are worth asking, and the relationship index answers.
///
/// # Errors
///
/// Returns [`IndexWriteError`] when there is no sessions directory, when
/// nothing lets go of the index, or when no snapshot could be walked or taken.
pub async fn relationship_migration_candidates(
    store: &SessionStore,
    continuation: MigrationCursor,
    host: &SessionHost<'_>,
) -> Result<MigrationCandidatePage, IndexWriteError> {
    let Some(sessions) = store.root().sessions() else {
        return Err(SessionOpenError::NotFound.into());
    };
    if store.root().mode() == OpenMode::ReadOnly {
        return Ok(summary_index::read_migration_candidate_page(sessions, continuation).await?);
    }
    // Anything this cannot read is left to the snapshot path below, which
    // replaces what it can and refuses what it cannot.
    if let Ok(Some(page)) = summary_index::read_lone_session_migration_page(sessions, continuation).await {
        return Ok(page);
    }

    let _claim = sessions
        .lock(
            &index_claim_name(),
            INDEX_REBUILD_WAIT,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await?;
    if let Ok(page) = summary_index::read_migration_candidate_page(sessions, continuation).await {
        return Ok(page);
    }
    summary_index::refresh_migration_snapshot(sessions).await?;
    Ok(summary_index::read_migration_candidate_page(sessions, MigrationCursor::default()).await?)
}

/// Why the index could not be written to.
#[derive(Debug, thiserror::Error)]
pub enum IndexWriteError {
    /// There is no sessions directory to write to, or it was opened read-only.
    #[error(transparent)]
    Unavailable(#[from] SessionOpenError),
    /// The directory would not take the new index.
    #[error(transparent)]
    Index(#[from] summary_index::IndexError),
    /// Nothing claimed the index, so it was left as it was.
    #[error(transparent)]
    Claim(#[from] LockError),
}

/// Rewrites what one indexed session is called.
///
/// The index freezes what to show for a session once it has anything to show,
/// so a session that gets renamed has to be renamed here too or the picker
/// keeps offering it under the name it was first given. A session the index
/// does not hold is not added: the index says what a walk already found, and a
/// rename is not a discovery.
///
/// # Errors
///
/// Returns [`IndexWriteError`] when there is no writable sessions directory or
/// when the index would not read or write back.
pub async fn set_indexed_title(
    store: &SessionStore,
    session_id: &SessionId,
    title: &str,
) -> Result<(), IndexWriteError> {
    let sessions = store.require_writable()?;
    let index = summary_index::read_index(sessions).await?;
    let mut summaries = index.summaries().to_vec();
    let Some(renamed) = summaries.iter_mut().find(|summary| &summary.id == session_id) else {
        return Ok(());
    };
    renamed.title = Some(title.to_owned());
    renamed.display_metadata_present = true;
    summary_index::write_index(sessions, &SessionIndex::new(summaries)).await?;
    Ok(())
}

/// Says the index is not to be trusted until something rebuilds it.
///
/// This is how a change nothing else can express reaches a listing: rather than
/// working out which rows went stale, the whole index is set aside and the next
/// listing walks the directory and writes a fresh one.
///
/// # Errors
///
/// Returns [`IndexWriteError`] when there is no writable sessions directory,
/// when nothing else lets go of the index, or when the mark would not be
/// written.
pub async fn invalidate_index(store: &SessionStore, host: &SessionHost<'_>) -> Result<(), IndexWriteError> {
    let sessions = store.require_writable()?;
    let _claim = sessions
        .lock(
            &index_claim_name(),
            INDEX_REBUILD_WAIT,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await?;
    summary_index::write_index_marker(sessions).await?;
    Ok(())
}

/// The name of the file one run holds while it rebuilds the index.
fn index_claim_name() -> LeafName {
    crate::own_names::fixed_leaf(LATEST_SESSIONS_LOCK_FILE)
}

/// The page the index already holds, with anything stale on it filled back in.
///
/// A row the index has not caught up with is filled in rather than thrown away,
/// because throwing the page away means walking the whole directory again to
/// learn what one session is called.
async fn indexed_resumable_page(
    store: &SessionStore,
    options: &PageOptions,
    host: &SessionHost<'_>,
) -> Option<IndexedPage> {
    let sessions = store.root().sessions()?;
    let index = summary_index::read_index(sessions).await.ok()?;
    let reconciled = reconcile_index(store, sessions, index, DiscoveryMode::ReadOnlyList, host).await?;
    let mut page = summary_index::resumable_page(&reconciled.summaries, options);
    if any_missing_display_metadata(&page.summaries) {
        refresh_missing_display_metadata(store, &mut page.summaries, host).await;
    }
    Some(IndexedPage {
        page,
        agreement: reconciled.agreement,
    })
}

/// A page answered out of the index, and whether the index was in step.
struct IndexedPage {
    page: ResumableSessionPage,
    agreement: IndexAgreement,
}

/// Whether the index named exactly the sessions the directory holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexAgreement {
    /// Every readable session is in it and every row has its directory.
    Agrees,
    /// A session arrived or left without the index hearing of it.
    Drifted,
}

/// The index, put back in step with what the sessions directory holds.
struct ReconciledIndex {
    summaries: Vec<SessionSummary>,
    skipped_invalid: usize,
    agreement: IndexAgreement,
    unindexed: HashSet<String>,
}

impl ReconciledIndex {
    /// Whether this row came out of the index rather than off the disk just now.
    fn is_indexed(&self, summary: &SessionSummary) -> bool {
        !self.unindexed.contains(summary.id.as_str())
    }
}

/// Squares the index with the names in the sessions directory.
///
/// The runs that write sessions keep the index current, so a session that
/// arrived another way, copied in or restored from a backup, is one the index
/// never heard of, and one removed by hand is one it still names. Asking the
/// directory for its names reads no session file, so every answer out of the
/// index asks: a name the index lacks is read the way a walk reads it, and a row
/// whose directory is gone is dropped. A session that will not read is never in
/// the index, so it is read again each time and counted the way a walk counts
/// it; that cost grows with the damaged sessions, not with all of them.
async fn reconcile_index(
    store: &SessionStore,
    sessions: &PrivateStore,
    index: SessionIndex,
    mode: DiscoveryMode,
    host: &SessionHost<'_>,
) -> Option<ReconciledIndex> {
    let mut children = sessions.handle().children().await.ok()?;
    children.sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));
    let present: HashSet<&str> = children.iter().map(LeafName::as_str).collect();
    let mut summaries = index.into_summaries();
    let indexed_rows = summaries.len();
    summaries.retain(|summary| present.contains(summary.id.as_str()));
    let mut agreement = if summaries.len() == indexed_rows {
        IndexAgreement::Agrees
    } else {
        IndexAgreement::Drifted
    };
    let indexed: HashSet<String> = summaries.iter().map(|summary| summary.id.as_str().to_owned()).collect();
    let mut skipped_invalid = 0;
    let mut unindexed = HashSet::new();
    for child in &children {
        if host.cancel.is_cancelled() {
            return None;
        }
        if indexed.contains(child.as_str()) {
            continue;
        }
        match summarize_child(store, sessions, child, mode, host).await {
            ChildReading::NotASession => {}
            ChildReading::Unreadable => skipped_invalid += 1,
            ChildReading::Listable(summary) => {
                unindexed.insert(summary.id.as_str().to_owned());
                summaries.push(*summary);
                agreement = IndexAgreement::Drifted;
            }
        }
    }
    summary_index::sort_newest_first(&mut summaries);
    Some(ReconciledIndex {
        summaries,
        skipped_invalid,
        agreement,
        unindexed,
    })
}

/// Rebuilds the index, then pages through what was just written.
///
/// A store that may write does this rather than answer out of a walk it throws
/// away: the walk is what the index is for, and a listing that keeps redoing it
/// is a listing that never gets faster. The index is claimed first so two runs
/// of the runtime do not both rebuild it, and it is read again inside the claim because
/// the run that held it may have rebuilt it already.
///
/// Nothing here refuses the listing. Every way this can fail leaves the walk
/// still able to answer, and a person asking which session to go back to is not
/// asking about the index.
async fn backfill_resumable_page(
    store: &SessionStore,
    options: &PageOptions,
    host: &SessionHost<'_>,
) -> Option<ResumableSessionPage> {
    let sessions = store.root().sessions()?;
    let _claim = sessions
        .lock(
            &index_claim_name(),
            INDEX_REBUILD_WAIT,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await
        .ok()?;
    if let Some(IndexedPage {
        page,
        agreement: IndexAgreement::Agrees,
    }) = indexed_resumable_page(store, options, host).await
    {
        return Some(page);
    }

    let before = SourceStamps::take(store).await;
    let mut summaries = scan(store, DiscoveryMode::ReadOnlyList, host).await.summaries;
    refresh_missing_display_metadata(store, &mut summaries, host).await;
    let page = summary_index::resumable_page(&summaries, options);
    if host.cancel.is_cancelled() || before.is_none() || SourceStamps::take(store).await != before {
        return Some(page);
    }
    let index = SessionIndex::new(summaries.clone());
    summary_index::write_index(sessions, &index).await.ok()?;
    summary_index::remove_index_marker(sessions).await.ok()?;
    Some(page)
}

/// The files a session is read from, as they stood at one moment.
///
/// A walk that rebuilds the index stamps every session before it reads any and
/// again after, and writes nothing if the two differ: a session appended to,
/// replaced, moved or taken away while the walk was reading would otherwise be
/// published as whatever half of it the walk happened to see. The directory is
/// known by identity alone, because naming a session writes a sidecar into it,
/// and that sidecar is not one of the files a row is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceStamp {
    directory: DirectoryIdentity,
    files: [Option<Stat>; SOURCE_FILES.len()],
}

/// Which directory a session is, as the host counts directories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirectoryIdentity {
    inode: u64,
    device: u64,
}

/// Every session directory a walk would read, each with its stamp.
#[derive(Debug, PartialEq, Eq)]
struct SourceStamps(Vec<(String, Option<SourceStamp>)>);

impl SourceStamps {
    /// Stamps the sessions directory, or nothing when it cannot be walked.
    async fn take(store: &SessionStore) -> Option<Self> {
        let sessions = store.root().sessions()?;
        let mut children = sessions.handle().children().await.ok()?;
        children.sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));
        let mut stamps = Vec::with_capacity(children.len());
        for child in children {
            if child.as_str() == LATEST_SESSIONS_DIR {
                continue;
            }
            let Ok(Some(stat)) = sessions.handle().stat_child(&child).await else {
                continue;
            };
            if stat.kind != FileKind::Directory || SessionId::new(child.as_str()).is_err() {
                continue;
            }
            let stamp = SourceStamp::take(sessions, &child, stat).await;
            stamps.push((child.as_str().to_owned(), stamp));
        }
        Some(Self(stamps))
    }
}

impl SourceStamp {
    async fn take(sessions: &PrivateStore, name: &LeafName, stat: Stat) -> Option<Self> {
        let dir = sessions.handle().open_child_dir(name).await.ok()??;
        let mut files = [None; SOURCE_FILES.len()];
        for (slot, file) in files.iter_mut().zip(SOURCE_FILES) {
            let leaf = crate::own_names::fixed_leaf(file);
            *slot = dir.stat_child(&leaf).await.ok()?;
        }
        Some(Self {
            directory: DirectoryIdentity {
                inode: stat.inode,
                device: stat.device,
            },
            files,
        })
    }
}

/// Fills in what each session is called, for the ones stored without a name.
///
/// The sidecar answers first because it is one small read and is frozen once
/// written. Failing that the session is read back, which is a replay, and only
/// for a log short enough that a person waiting on a listing does not notice.
/// A session too long for that keeps the name it fell back to: a listing that
/// stalls is worse than one that shows a session as untitled.
pub async fn refresh_missing_display_metadata(
    store: &SessionStore,
    summaries: &mut [SessionSummary],
    host: &SessionHost<'_>,
) {
    for summary in summaries.iter_mut() {
        if !summary.needs_display_metadata() {
            continue;
        }
        if adopt_frozen_sidecar(store, summary).await {
            continue;
        }
        let Some(bytes) = display_metadata_replay_source_bytes(store, &summary.id).await else {
            continue;
        };
        if bytes > SYNCHRONOUS_DISPLAY_METADATA_REPLAY_MAX_BYTES {
            continue;
        }
        let Ok(detail) = store
            .load_read_only_detail(&summary.id, &ResumeOptions::default(), host)
            .await
        else {
            continue;
        };
        *summary = detail.summary;
        if summary.display_metadata_present && store.root().mode() == OpenMode::Writable {
            write_display_sidecar_from_summary(store, summary).await;
        }
    }
}

/// Takes what a session was already named, when it says so beside its log.
async fn adopt_frozen_sidecar(store: &SessionStore, summary: &mut SessionSummary) -> bool {
    let Ok(dir) = store.open_session_dir(&summary.id).await else {
        return false;
    };
    let Ok(display) = DisplayMetadata::read_sidecar_or_fallback(&PrivateStore::new(dir)).await else {
        return false;
    };
    if !display.is_present() {
        return false;
    }
    summary.title = Some(display.title().to_owned());
    summary.preview = display.preview().map(str::to_owned);
    summary.display_metadata_present = true;
    true
}

/// How much would have to be read back to work out what a session is called.
async fn display_metadata_replay_source_bytes(store: &SessionStore, session_id: &SessionId) -> Option<u64> {
    let dir = store.open_session_dir(session_id).await.ok()?;
    for name in [EVENTS_FILE, SESSION_JSON_FILE] {
        if let Ok(Some(file)) = open_session_file(dir.as_ref(), name, OpenMode::ReadOnly).await
            && let Ok(stat) = file.stat().await
        {
            return Some(stat.size);
        }
    }
    None
}

/// Writes down what a session turned out to be called, so nothing replays it
/// again to find out.
async fn write_display_sidecar_from_summary(store: &SessionStore, summary: &SessionSummary) {
    let Some(title) = summary.title.as_deref() else {
        return;
    };
    let Ok(dir) = store.open_session_dir(&summary.id).await else {
        return;
    };
    let display = DisplayMetadata::Present {
        title: title.to_owned(),
        preview: summary.preview.clone(),
        origin_workspace_root: summary
            .origin_workspace_root
            .as_ref()
            .map(|root| root.as_str().to_owned()),
    };
    let _ = display.write_sidecar(&PrivateStore::new(dir)).await;
}

/// The newest readable session on this machine.
///
/// # Errors
///
/// Returns [`NoLatestSessionError`], which says whether there was nothing to read or
/// nothing that read back.
pub async fn latest_summary(
    store: &SessionStore,
    host: &SessionHost<'_>,
) -> Result<SessionSummary, NoLatestSessionError> {
    newest(scan(store, DiscoveryMode::GlobalReadOnlyLast, host).await)
}

/// The newest readable session filed under a project.
///
/// The project is asked for rather than taken from the store, because a
/// recovery works out what a project's latest should become while running in
/// another one.
///
/// # Errors
///
/// Returns [`NoLatestSessionError`], which says whether there was nothing to read or
/// nothing that read back.
pub async fn latest_workspace_summary(
    store: &SessionStore,
    workspace_root: &WorkspaceRoot,
    host: &SessionHost<'_>,
) -> Result<SessionSummary, NoLatestSessionError> {
    let mut scan = scan(store, DiscoveryMode::GlobalReadOnlyLast, host).await;
    retain_workspace(&mut scan.summaries, workspace_root);
    newest(scan)
}

/// The newest readable session filed under a project, other than `left_out`.
pub(crate) async fn latest_workspace_summary_except(
    store: &SessionStore,
    workspace_root: &WorkspaceRoot,
    left_out: &SessionId,
    host: &SessionHost<'_>,
) -> Option<SessionSummary> {
    let mut scan = scan(store, DiscoveryMode::GlobalReadOnlyLast, host).await;
    retain_workspace(&mut scan.summaries, workspace_root);
    scan.summaries.retain(|summary| summary.id != *left_out);
    newest(scan).ok()
}

/// One page of a session's turns, newest turn last.
///
/// # Errors
///
/// Returns [`LoadHistoryPageError`], which says whether the session was not
/// there, was not readable, or has moved since the cursor was handed out.
pub async fn load_history_page(
    store: &SessionStore,
    session_id: &SessionId,
    cursor: Option<&str>,
    limit: usize,
    host: &SessionHost<'_>,
) -> Result<HistoryPage, LoadHistoryPageError> {
    let state = store
        .load_read_only(session_id, &crate::store_types::ResumeOptions::default(), host)
        .await
        .map_err(history_page_load_failure)?;
    cut_history_page(&state, cursor, limit)
}

/// What a session that would not read costs a request for a page of its turns.
fn history_page_load_failure(error: ReadError) -> LoadHistoryPageError {
    match error {
        ReadError::Open(SessionOpenError::NotFound) => LoadHistoryPageError::SessionNotFound,
        ReadError::Open(SessionOpenError::PathUnsafe) => LoadHistoryPageError::SessionPathUnsafe,
        ReadError::Boundary(boundary) => boundary.into(),
        ReadError::Malformed(_) => LoadHistoryPageError::CorruptSession,
        _ => LoadHistoryPageError::SessionStoreUnavailable,
    }
}

fn page_options(
    store: &SessionStore,
    scope: SessionListScope,
    continuation: Option<ResumableSessionContinuation>,
    limit: usize,
) -> Result<PageOptions, InvalidSessionListLimitError> {
    if limit > SESSION_LIST_MAX_LIMIT {
        return Err(InvalidSessionListLimitError);
    }
    let limit = NonZeroUsize::new(limit).ok_or(InvalidSessionListLimitError)?;
    let mut options = PageOptions::new(limit);
    if scope == SessionListScope::CurrentWorkspace {
        options = options.in_workspace(store.workspace_root().clone());
    }
    if let Some(continuation) = continuation {
        options = options.after(continuation);
    }
    Ok(options)
}

fn newest(scan: SessionSummaryScan) -> Result<SessionSummary, NoLatestSessionError> {
    let SessionSummaryScan {
        mut summaries,
        skipped_invalid,
    } = scan;
    if summaries.is_empty() {
        return Err(if skipped_invalid > 0 {
            NoLatestSessionError::NoneReadable
        } else {
            NoLatestSessionError::NoneSaved
        });
    }
    Ok(summaries.remove(0))
}

/// Reads every session in the directory into a summary, newest first.
///
/// A name that is not one a session may be stored under is not a session and is
/// passed over without a word; a name that is one and would not read is counted.
/// The difference matters: the first is somebody else's file in the runtime's directory,
/// and the second is a session a person may be looking for.
pub async fn scan(store: &SessionStore, mode: DiscoveryMode, host: &SessionHost<'_>) -> SessionSummaryScan {
    let mut scan = SessionSummaryScan::default();
    let Some(sessions) = store.root().sessions() else {
        return scan;
    };
    let Ok(mut children) = sessions.handle().children().await else {
        return scan;
    };
    children.sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));

    for child in children {
        if host.cancel.is_cancelled() {
            break;
        }
        match summarize_child(store, sessions, &child, mode, host).await {
            ChildReading::NotASession => {}
            ChildReading::Unreadable => scan.skipped_invalid += 1,
            ChildReading::Listable(summary) => scan.summaries.push(*summary),
        }
    }

    summary_index::sort_newest_first(&mut scan.summaries);
    if mode == DiscoveryMode::GlobalReadOnlyLast
        && let Some(selected) = scan.summaries.first()
    {
        log_discovery(
            host.tracer,
            &DiscoveryEvent {
                mode,
                session_id: selected.id.as_str(),
                storage: None,
                projection: None,
                cause: DiscoveryCause::Listable,
                outcome: DiscoveryOutcome::Selected,
                failure: None,
            },
        );
    }
    scan
}

/// What one entry of the sessions directory turned out to be.
enum ChildReading {
    /// Somebody else's file in the runtime's directory.
    NotASession,
    /// A session that would not read.
    Unreadable,
    /// A session, read into its row.
    Listable(Box<SessionSummary>),
}

/// Reads one entry of the sessions directory into a row, the way a walk does.
async fn summarize_child(
    store: &SessionStore,
    sessions: &PrivateStore,
    child: &LeafName,
    mode: DiscoveryMode,
    host: &SessionHost<'_>,
) -> ChildReading {
    if child.as_str() == LATEST_SESSIONS_DIR {
        return ChildReading::NotASession;
    }
    let Ok(session_id) = SessionId::new(child.as_str()) else {
        return ChildReading::NotASession;
    };
    if !matches!(
        sessions.handle().stat_child(child).await,
        Ok(Some(stat)) if stat.kind == FileKind::Directory
    ) {
        return ChildReading::NotASession;
    }
    let dir = match store.open_session_dir(&session_id).await {
        Ok(dir) => PrivateStore::new(dir),
        Err(error) => {
            log_discovery_error(host.tracer, mode, session_id.as_str(), None, None, error.into());
            return ChildReading::Unreadable;
        }
    };
    let mut candidate = match classify_read_only_candidate(&dir, &session_id).await {
        Ok(candidate) => candidate,
        Err(error) => {
            log_discovery_error(host.tracer, mode, session_id.as_str(), None, None, error.into());
            return ChildReading::Unreadable;
        }
    };
    candidate.summary.has_managed_children = owns_any_subagent(store, &session_id).await;
    log_discovery(
        host.tracer,
        &DiscoveryEvent {
            mode,
            session_id: session_id.as_str(),
            storage: Some(candidate.storage),
            projection: Some(candidate.projection_state),
            cause: DiscoveryCause::Listable,
            outcome: DiscoveryOutcome::Retained,
            failure: None,
        },
    );
    ChildReading::Listable(Box::new(candidate.summary))
}

/// Whether a session already accepted by a listing owns any subagent session.
///
/// A session whose children cannot be looked at is read as owning none. The
/// reference does the same: this decides whether a listing offers to resume a
/// session with nothing said in it, and a listing is not the place to raise
/// what is wrong with a session's storage.
async fn owns_any_subagent(store: &SessionStore, session_id: &SessionId) -> bool {
    let Ok(dir) = store.open_session_dir(session_id).await else {
        return false;
    };
    let display_path = layout::session_dir(store.root().display_root(), session_id);
    let Ok(mut capability) =
        SessionChildCapability::init_subagent_control(dir, display_path.to_string_lossy(), ChildMode::ReadOnly).await
    else {
        return false;
    };
    capability.owns_any_subagent().await.unwrap_or(false)
}

#[cfg(test)]
#[path = "listing_tests.rs"]
mod tests;
