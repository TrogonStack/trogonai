//! Which session a project was last in, and how that answer survives a crash.
//!
//! What lives here is what the bytes mean: the digest that names the file, the
//! two records that may be in it, the rule that decides which of two sessions
//! is the later one, and what a reader is allowed to conclude from a pointer it
//! just read. Opening the directory, taking the lock and replacing the file
//! belong to the store.

use crate::constants::LATEST_POINTER_SCHEMA_VERSION;
use crate::constants::LATEST_POINTER_WRITE_CANNOT_FAIL as WRITE_CANNOT_FAIL;
pub use crate::constants::LATEST_SESSIONS_DIR;
pub use crate::constants::LATEST_SESSIONS_LOCK_FILE;
pub use crate::constants::MAX_LATEST_POINTER_BYTES;
use std::fmt::Write as _;
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use trogonai_harness_host::{
    CancelToken, Clock, DurableError, HostFailureError, LeafName, LockError, PrivateDirHandle, PrivateFileHandle,
    PrivateFileLock, PrivateStore, Timer,
};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ContentHash, SessionId};

use crate::discovery::summary_from_state;
use crate::durable_state::DurableSessionState;
use crate::layout::WorkspaceRoot;
use crate::summary_index::{
    IndexError, SessionIndex, read_index, remove_index_marker, write_index, write_index_marker,
};

/// What was stored under `latest/` is not a pointer, or is not this project's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("what was stored is not a latest pointer for this project")]
pub struct PointerError;

/// How far along a pointer write got.
///
/// A pointer is written `pending` before the session it names is durable and
/// rewritten `ready` afterwards, so the two phases can be told apart by anyone
/// who reads the file in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerStatus {
    /// The session is being written and is not yet safe to resume.
    Pending,
    /// The session is durable and is the one this project was last in.
    Ready,
}

impl PointerStatus {
    /// The word this status is stored as.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
        }
    }
}

/// The session a project was last in, as a ready pointer names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestPointer {
    /// The session to resume.
    pub session_id: SessionId,
    /// When that session was last written.
    pub updated_at: UnixMillis,
}

/// A session that could become a project's latest, and when it last moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestCandidate {
    /// The session under consideration.
    pub session_id: SessionId,
    /// When it was last written.
    pub updated_at: UnixMillis,
}

impl LatestCandidate {
    /// The candidate a session's own durable state stands for.
    #[must_use]
    pub fn from_state(state: &DurableSessionState) -> Self {
        Self {
            session_id: state.id.clone(),
            updated_at: state.updated_at,
        }
    }
}

/// What the pointer file looked like when a decision about it was made.
///
/// A writer that means to replace a pointer records this first and refuses the
/// write if the file has changed underneath it, so two runs racing on the same
/// project cannot each conclude they saw the same thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatestSnapshotToken {
    /// There was no pointer file for this project.
    Missing,
    /// There was one, and this is what it was.
    File {
        /// Which file on the filesystem it was.
        inode: u128,
        /// How long it was.
        size: u64,
        /// When its contents last changed.
        mtime_ns: i128,
        /// When its metadata last changed.
        ctime_ns: i128,
    },
}

/// Replacing a project's latest pointer, but only if it still names one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConditionalLatestReplacement {
    /// The session the pointer has to still name for the replacement to happen.
    pub expected_current_id: SessionId,
    /// What to put there instead, or nothing when no session is left to name.
    pub discovered_latest: Option<LatestCandidate>,
    /// What the pointer file was when this was decided.
    pub observed_snapshot: LatestSnapshotToken,
}

/// What the session index should be left as once the current work finishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitialIndexEffect {
    /// Keep the index up to date as usual.
    Maintain,
    /// Leave the index exactly as it is.
    Preserve,
    /// Take this session out of the pointer, if the pointer still names it.
    ReplaceLatestIfCurrent(ConditionalLatestReplacement),
}

/// A pointer file as it was stored, before anyone has judged what it says.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerDocument {
    /// The version of the record, which has to be one this runtime knows.
    pub schema_version: i64,
    /// How far along the write got.
    pub status: String,
    /// The project the pointer belongs to.
    pub workspace_root: String,
    /// The session it names, when it names one.
    pub session_id: Option<String>,
    /// When that session was last written, which only a ready pointer says.
    pub updated_at_ms: Option<i64>,
}

/// Whether `left` is the later of two candidates.
///
/// Two sessions written in the same millisecond are ordered by name, so the
/// answer never depends on which one happened to be looked at first.
#[must_use]
pub fn latest_candidate_newer(left: &LatestCandidate, right: &LatestCandidate) -> bool {
    if left.updated_at != right.updated_at {
        return left.updated_at.as_millis() > right.updated_at.as_millis();
    }
    left.session_id.as_str() > right.session_id.as_str()
}

/// Whether a candidate is later than the session that is running now.
#[must_use]
pub fn latest_candidate_newer_than_state(candidate: &LatestCandidate, state: &DurableSessionState) -> bool {
    latest_candidate_newer(candidate, &LatestCandidate::from_state(state))
}

/// The name of the file holding this project's pointer.
///
/// The digest is what keeps one project from reading another's pointer, and
/// what keeps a project whose path contains a separator from naming a file
/// somewhere else.
#[must_use]
pub fn latest_pointer_filename(workspace_root: &WorkspaceRoot) -> String {
    format!("{}.json", ContentHash::of(workspace_root.as_str().as_bytes()))
}

/// The bytes of a pointer naming `session_id` for `workspace_root`.
#[must_use]
pub fn encode_latest_pointer(
    workspace_root: &WorkspaceRoot,
    status: PointerStatus,
    session_id: &SessionId,
    updated_at: Option<UnixMillis>,
) -> String {
    let mut out = String::new();
    write!(out, "{{\"schema_version\":{LATEST_POINTER_SCHEMA_VERSION},\"status\":").expect(WRITE_CANNOT_FAIL);
    out.push_str(&json_string(status.as_str()));
    out.push_str(",\"workspace_root\":");
    out.push_str(&json_string(workspace_root.as_str()));
    out.push_str(",\"session_id\":");
    out.push_str(&json_string(session_id.as_str()));
    out.push_str(",\"updated_at_ms\":");
    match updated_at {
        Some(moment) => write!(out, "{}", moment.as_millis()).expect(WRITE_CANNOT_FAIL),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

/// What a pointer file says, once it is agreed to be this project's.
///
/// # Errors
///
/// Answers [`PointerError`] for anything that is not a record of the version
/// this runtime writes, and for a record belonging to another project.
pub fn decode_latest_pointer(bytes: &[u8], workspace_root: &WorkspaceRoot) -> Result<PointerDocument, PointerError> {
    if bytes.len() > MAX_LATEST_POINTER_BYTES {
        return Err(PointerError);
    }
    let document: PointerDocument = serde_json::from_slice(bytes).map_err(|_| PointerError)?;
    if document.schema_version != LATEST_POINTER_SCHEMA_VERSION || document.workspace_root != workspace_root.as_str() {
        return Err(PointerError);
    }
    Ok(document)
}

/// The durable session this pointer names.
///
/// # Errors
///
/// Answers [`PointerError`] for a pointer that is still pending, that names no
/// session, that gives no moment, or that names something no session could be
/// called.
pub fn ready_pointer(bytes: &[u8], workspace_root: &WorkspaceRoot) -> Result<LatestPointer, PointerError> {
    let document = decode_latest_pointer(bytes, workspace_root)?;
    if document.status != PointerStatus::Ready.as_str() {
        return Err(PointerError);
    }
    let session_id = document.session_id.ok_or(PointerError)?;
    let updated_at_ms = document.updated_at_ms.ok_or(PointerError)?;
    Ok(LatestPointer {
        session_id: SessionId::new(session_id).map_err(|_| PointerError)?,
        updated_at: UnixMillis::new(updated_at_ms),
    })
}

/// The session a pointer was still in the middle of committing, if it was.
///
/// A ready pointer answers `None`: there is nothing left half-written about it.
///
/// # Errors
///
/// Answers [`PointerError`] for a pointer that is neither ready nor pending,
/// for a pending pointer that claims a moment it cannot yet know, and for one
/// naming something no session could be called.
pub fn pending_session_id(bytes: &[u8], workspace_root: &WorkspaceRoot) -> Result<Option<SessionId>, PointerError> {
    let document = decode_latest_pointer(bytes, workspace_root)?;
    if document.status == PointerStatus::Ready.as_str() {
        return Ok(None);
    }
    if document.status != PointerStatus::Pending.as_str() || document.updated_at_ms.is_some() {
        return Err(PointerError);
    }
    let session_id = document.session_id.ok_or(PointerError)?;
    Ok(Some(SessionId::new(session_id).map_err(|_| PointerError)?))
}

/// Why a project's latest pointer could not be read or moved.
#[derive(Debug, thiserror::Error)]
pub enum LatestError {
    /// Another run is committing, and this one will not wait any longer.
    #[error("another run holds the commit boundary")]
    BoundaryUnavailable,
    /// The pointer changed between being read and being replaced.
    #[error("the latest pointer changed since it was read")]
    BaselineChanged,
    /// Something that is not a private directory holds the name the runtime uses.
    #[error("the sessions directory holds something trogonai will not use")]
    PathUnsafe,
    /// What is there is not a pointer this runtime wrote.
    #[error("what is there is not a pointer trogonai wrote")]
    Invalid,
    /// The caller stopped waiting.
    #[error("the commit was given up on")]
    Cancelled,
    /// The directory would not take the new contents.
    #[error(transparent)]
    Durable(#[from] DurableError),
    /// The directory could not be asked.
    #[error(transparent)]
    Host(#[from] HostFailureError),
    /// The session index could not be read or written.
    #[error(transparent)]
    Index(#[from] IndexError),
}

impl From<LockError> for LatestError {
    fn from(error: LockError) -> Self {
        match error {
            // A lock nobody can take and a lock the filesystem does not offer
            // are the same thing to a commit: there is no boundary to stand at.
            LockError::Busy | LockError::Unsupported => Self::BoundaryUnavailable,
            LockError::Cancelled => Self::Cancelled,
            LockError::Unavailable(error) => Self::Durable(error),
        }
    }
}

/// How long a commit waits for the boundary, and what it waits against.
///
/// The four travel together because none of them is a decision the commit
/// makes: the deadline comes from configuration and the other three are the
/// host, so a caller that has one has all of them.
pub struct CommitWait<'a> {
    /// How long to keep asking for the lock before giving up.
    pub within: Duration,
    /// Clock used to measure the wait.
    pub clock: &'a dyn Clock,
    /// What the wait sleeps on between asks.
    pub timer: &'a dyn Timer,
    /// What the caller gives up through.
    pub cancel: &'a CancelToken,
}

/// The pointer half of committing a session, held across the commit.
///
/// A commit writes the pointer twice: `pending` before the session is durable,
/// naming the session being written, and `ready` afterwards, naming whichever
/// session is genuinely the project's latest. Between the two the cache holds
/// the boundary lock and what it read before it started writing, so that the
/// second write can tell what the first one displaced.
pub struct LatestCache {
    /// The sessions directory the pointers live under.
    sessions: PrivateStore,
    /// The boundary, held from `begin` until `publish` or `abort`.
    lock: Option<PrivateFileLock>,
    /// The projects whose pointers were written pending, in the order written.
    pending_workspace_roots: Vec<WorkspaceRoot>,
    /// What the project's pointer said before this commit touched it.
    prior_ready: Option<LatestPointer>,
    /// The index as it was before the marker went down.
    prior_index: Option<SessionIndex>,
    /// What this commit is to do about the index and the pointer.
    next_index_effect: InitialIndexEffect,
}

impl LatestCache {
    /// A cache over `sessions` that will do `initial_index_effect` on publish.
    #[must_use]
    pub fn new(sessions: PrivateStore, initial_index_effect: InitialIndexEffect) -> Self {
        Self {
            sessions,
            lock: None,
            pending_workspace_roots: Vec::new(),
            prior_ready: None,
            prior_index: None,
            next_index_effect: initial_index_effect,
        }
    }

    pub(crate) fn prior_ready(&self) -> Option<LatestPointer> {
        self.prior_ready.clone()
    }

    /// Whether the project's ready pointer already names `session_id`, with no
    /// first-commit index work still owed.
    pub(crate) async fn names(&self, session_id: &SessionId, workspace_root: &WorkspaceRoot) -> bool {
        if !matches!(self.next_index_effect, InitialIndexEffect::Maintain) {
            return false;
        }
        matches!(
            read_latest_pointer(&self.sessions, workspace_root).await,
            Ok(Some(pointer)) if pointer.session_id == *session_id
        )
    }

    /// Takes the boundary and writes the pending pointers.
    ///
    /// Both roots are written, because a session that has moved between
    /// projects leaves the project it came from without a latest and the one it
    /// went to with a stale one, and a person resuming either should be told the
    /// commit is in progress rather than shown the wrong session.
    ///
    /// # Errors
    ///
    /// [`LatestError::BoundaryUnavailable`] when another run holds the
    /// boundary, [`LatestError::BaselineChanged`] when the pointer this commit
    /// meant to replace is no longer the one that was read, and the host and
    /// index errors underneath. A failure releases the boundary and forgets
    /// what was read, so the caller is never left holding half a commit.
    pub async fn begin(
        &mut self,
        session_id: &SessionId,
        previous_workspace_root: &WorkspaceRoot,
        next_workspace_root: &WorkspaceRoot,
        wait: CommitWait<'_>,
    ) -> Result<(), LatestError> {
        if self.lock.is_none() {
            self.lock = Some(
                self.sessions
                    .lock(
                        &leaf(LATEST_SESSIONS_LOCK_FILE),
                        wait.within,
                        wait.clock,
                        wait.timer,
                        wait.cancel,
                    )
                    .await?,
            );
        }
        let outcome = self
            .prepare(session_id, previous_workspace_root, next_workspace_root)
            .await;
        if outcome.is_err() {
            self.abort();
            self.clear_prepared_state();
        }
        outcome
    }

    /// Writes the ready pointer and, unless asked not to, the index.
    ///
    /// The boundary is released and what was read is forgotten either way: a
    /// commit that could not finish still finished holding the lock.
    ///
    /// # Errors
    ///
    /// The host and index errors underneath.
    pub async fn publish(&mut self, state: &DurableSessionState) -> Result<(), LatestError> {
        let effect = mem::replace(&mut self.next_index_effect, InitialIndexEffect::Maintain);
        let outcome = self.publish_prepared(&effect, state).await;
        self.release_lock();
        self.clear_prepared_state();
        outcome
    }

    /// Gives up the boundary without publishing anything.
    ///
    /// The pending pointers stay where they are: a reader that finds one knows
    /// a commit was in progress, which is exactly what happened.
    pub fn abort(&mut self) {
        self.release_lock();
    }

    /// Does the reading and the pending writes, once the boundary is held.
    async fn prepare(
        &mut self,
        session_id: &SessionId,
        previous_workspace_root: &WorkspaceRoot,
        next_workspace_root: &WorkspaceRoot,
    ) -> Result<(), LatestError> {
        if let InitialIndexEffect::ReplaceLatestIfCurrent(replacement) = &self.next_index_effect {
            let observed = replacement.observed_snapshot;
            if read_latest_snapshot_token(&self.sessions, next_workspace_root).await? != observed {
                return Err(LatestError::BaselineChanged);
            }
        }
        if self.prior_ready.is_none() {
            // A pointer that cannot be read is a pointer this commit is about
            // to overwrite anyway, so it is nothing to stop for.
            self.prior_ready = read_latest_pointer(&self.sessions, next_workspace_root)
                .await
                .unwrap_or(None);
        }
        if !matches!(self.next_index_effect, InitialIndexEffect::Preserve) {
            if self.prior_index.is_none() {
                self.prior_index = read_index(&self.sessions).await.ok();
            }
            write_index_marker(&self.sessions).await?;
        }
        self.remember_pending_workspace(previous_workspace_root);
        self.remember_pending_workspace(next_workspace_root);
        for workspace_root in &self.pending_workspace_roots {
            self.write_pointer(workspace_root, PointerStatus::Pending, session_id, None)
                .await?;
        }
        Ok(())
    }

    /// Decides what the ready pointer should name, and writes it.
    async fn publish_prepared(
        &mut self,
        effect: &InitialIndexEffect,
        state: &DurableSessionState,
    ) -> Result<(), LatestError> {
        let mut prior_candidate = self.prior_ready.as_ref().map(|prior| LatestCandidate {
            session_id: prior.session_id.clone(),
            updated_at: prior.updated_at,
        });
        if let InitialIndexEffect::ReplaceLatestIfCurrent(replacement) = effect
            && let Some(discovered) = replacement.discovered_latest.as_ref()
            && prior_candidate
                .as_ref()
                .is_none_or(|prior| latest_candidate_newer(discovered, prior))
        {
            prior_candidate = Some(discovered.clone());
        }
        let names = match prior_candidate {
            // The pointer this commit is retiring is the one it was told to
            // replace, or the session committing now, so neither can keep it.
            Some(prior)
                if !replaces_current(effect, &prior, state) && latest_candidate_newer_than_state(&prior, state) =>
            {
                prior
            }
            _ => LatestCandidate::from_state(state),
        };
        self.write_pointer(
            &state.workspace_root,
            PointerStatus::Ready,
            &names.session_id,
            Some(names.updated_at),
        )
        .await?;
        if matches!(effect, InitialIndexEffect::Preserve) {
            return Ok(());
        }
        if let Some(index) = self.prior_index.as_mut() {
            let mut summary = summary_from_state(state);
            index.preserve_display_metadata(&mut summary);
            index.replace(summary);
            write_index(&self.sessions, index).await?;
            remove_index_marker(&self.sessions).await?;
        }
        Ok(())
    }

    /// Forgets everything read for a commit that is over.
    fn clear_prepared_state(&mut self) {
        self.pending_workspace_roots.clear();
        self.prior_ready = None;
        self.prior_index = None;
    }

    /// Gives up the boundary, if it is held.
    fn release_lock(&mut self) {
        self.lock = None;
    }

    /// Notes a project whose pointer this commit is to write, once.
    fn remember_pending_workspace(&mut self, workspace_root: &WorkspaceRoot) {
        if self.pending_workspace_roots.contains(workspace_root) {
            return;
        }
        self.pending_workspace_roots.push(workspace_root.clone());
    }

    /// Replaces one project's pointer, all of it or none of it.
    async fn write_pointer(
        &self,
        workspace_root: &WorkspaceRoot,
        status: PointerStatus,
        session_id: &SessionId,
        updated_at: Option<UnixMillis>,
    ) -> Result<(), LatestError> {
        let latest = self.sessions.child(&leaf(LATEST_SESSIONS_DIR)).await?;
        let text = encode_latest_pointer(workspace_root, status, session_id, updated_at);
        latest
            .replace(&leaf(&latest_pointer_filename(workspace_root)), text.as_bytes())
            .await?;
        Ok(())
    }
}

/// Whether the pointer standing now is one this commit is retiring.
fn replaces_current(effect: &InitialIndexEffect, prior: &LatestCandidate, state: &DurableSessionState) -> bool {
    match effect {
        InitialIndexEffect::ReplaceLatestIfCurrent(replacement) => {
            prior.session_id == replacement.expected_current_id || prior.session_id == state.id
        }
        InitialIndexEffect::Maintain | InitialIndexEffect::Preserve => false,
    }
}

/// What the project's pointer file is right now, closely enough to notice a
/// replacement.
///
/// The identity, the length and both timestamps are read together, because a
/// pointer replaced by a file of the same length in the same millisecond is
/// still a different file, and a durable replacement always makes one.
///
/// # Errors
///
/// [`LatestError::PathUnsafe`] when something that is not a directory holds the
/// name the runtime keeps pointers under, and [`LatestError::Invalid`] when the pointer
/// itself is a symlink, a directory, or a file somebody else also has a name
/// for.
pub async fn read_latest_snapshot_token(
    sessions: &PrivateStore,
    workspace_root: &WorkspaceRoot,
) -> Result<LatestSnapshotToken, LatestError> {
    let Some(latest) = open_latest_dir(sessions).await? else {
        return Ok(LatestSnapshotToken::Missing);
    };
    let Some(file) = open_pointer(latest.as_ref(), workspace_root).await? else {
        return Ok(LatestSnapshotToken::Missing);
    };
    let stat = file.stat().await?;
    if !stat.is_lone_file() {
        return Err(LatestError::Invalid);
    }
    Ok(LatestSnapshotToken::File {
        inode: u128::from(stat.inode),
        size: stat.size,
        mtime_ns: stat.modified_ns,
        ctime_ns: stat.changed_ns,
    })
}

/// The session a project's ready pointer names, if it has one.
///
/// # Errors
///
/// [`LatestError::Invalid`] when the pointer is there but is not a ready
/// pointer this runtime wrote, and the host errors underneath.
pub async fn read_latest_pointer(
    sessions: &PrivateStore,
    workspace_root: &WorkspaceRoot,
) -> Result<Option<LatestPointer>, LatestError> {
    let Some(bytes) = read_pointer_bytes(sessions, workspace_root).await? else {
        return Ok(None);
    };
    Ok(Some(
        ready_pointer(&bytes, workspace_root).map_err(|_| LatestError::Invalid)?,
    ))
}

/// The session a project's pointer was in the middle of committing, if it was.
///
/// # Errors
///
/// See [`read_latest_pointer`].
pub async fn read_pending_latest_session_id(
    sessions: &PrivateStore,
    workspace_root: &WorkspaceRoot,
) -> Result<Option<SessionId>, LatestError> {
    let Some(bytes) = read_pointer_bytes(sessions, workspace_root).await? else {
        return Ok(None);
    };
    pending_session_id(&bytes, workspace_root).map_err(|_| LatestError::Invalid)
}

/// The pointer file's bytes, when there is one to read.
async fn read_pointer_bytes(
    sessions: &PrivateStore,
    workspace_root: &WorkspaceRoot,
) -> Result<Option<Vec<u8>>, LatestError> {
    let Some(latest) = open_latest_dir(sessions).await? else {
        return Ok(None);
    };
    let Some(file) = open_pointer(latest.as_ref(), workspace_root).await? else {
        return Ok(None);
    };
    if !file.stat().await?.is_lone_file() {
        return Err(LatestError::Invalid);
    }
    file.read_all(MAX_LATEST_POINTER_BYTES)
        .await
        .map(Some)
        .map_err(|_| LatestError::Invalid)
}

/// The directory pointers are kept in, without making one.
async fn open_latest_dir(sessions: &PrivateStore) -> Result<Option<Arc<dyn PrivateDirHandle>>, LatestError> {
    match sessions.handle().open_child_dir(&leaf(LATEST_SESSIONS_DIR)).await {
        Ok(directory) => Ok(directory),
        Err(HostFailureError::NotFound) => Ok(None),
        Err(HostFailureError::Symlink | HostFailureError::WrongKind) => Err(LatestError::PathUnsafe),
        Err(failure) => Err(LatestError::Host(failure)),
    }
}

/// One project's pointer file, without making one.
async fn open_pointer(
    latest: &dyn PrivateDirHandle,
    workspace_root: &WorkspaceRoot,
) -> Result<Option<Box<dyn PrivateFileHandle>>, LatestError> {
    match latest
        .open_child_file(&leaf(&latest_pointer_filename(workspace_root)))
        .await
    {
        Ok(file) => Ok(file),
        Err(HostFailureError::NotFound) => Ok(None),
        Err(HostFailureError::Symlink | HostFailureError::WrongKind) => Err(LatestError::Invalid),
        Err(failure) => Err(LatestError::Host(failure)),
    }
}

/// A name the runtime chose for itself, which is therefore a name.
fn leaf(name: &str) -> LeafName {
    LeafName::new(name).expect("a name trogonai chose itself is a leaf name")
}

fn json_string(value: &str) -> String {
    serde_json::Value::String(value.to_owned()).to_string()
}

#[cfg(test)]
#[path = "latest_pointer_tests.rs"]
mod tests;
