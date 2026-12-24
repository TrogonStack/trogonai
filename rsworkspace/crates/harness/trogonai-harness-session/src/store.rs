//! Every session on this machine, as the runtime running in one project sees them.

pub(crate) use crate::constants::IMAGE_DIR;
use std::path::Path;
use std::sync::Arc;

use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::id::SessionId;

use crate::authority::{AuthorityClassification, AuthorityError, classify_authority, require_authority_fence_absent};
use crate::conversation_history::ConversationHistoryError;
use crate::conversation_storage::{
    ConversationStorageError, has_conversation_metadata, load_conversation_archive_detail_state,
    load_conversation_archive_state_if_present,
};
use crate::discovery::summary_from_state;
use crate::durable_state::DurableSessionState;
use crate::latest_pointer::{LatestError, LatestPointer, read_latest_pointer, read_pending_latest_session_id};
use crate::layout::{self, WorkspaceRoot};
use crate::log::{SessionOpenError, open_session_dir};
use crate::log_markers::{MANIFEST_FILE, OpenMode};
use crate::migration::{MigrationPreferenceSource, MigrationSettings, legacy_to_durable_state};
use crate::read_boundary::ReadBoundaryError;
use crate::root::{SessionsRoot, SubagentChildIdentityError};
use crate::store_types::{AUTOMATIC_LEGACY_MAX_BYTES, ReadOnlyDetail, ResumeOptions, StateSummary, StorageFormat};
use crate::stored_session::{SchemaVersion, SessionFormatError, parse_schema_version, parse_stored_session};
use crate::summary_index;
use crate::summary_scan::DEFAULT_RESUME_PAGE_LIMIT;
use crate::writable::SessionHost;

/// The sessions directory, the project the runtime is in, and how long a page is.
#[derive(Debug, Clone)]
pub struct SessionStore {
    root: SessionsRoot,
    workspace_root: WorkspaceRoot,
    settings: Arc<dyn MigrationSettings>,
    resume_page_limit: usize,
}

/// Why a session could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// There is no such session, or it is not one to read.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// The log does not read back as a session.
    #[error(transparent)]
    Boundary(#[from] ReadBoundaryError),
    /// The directory does not say whose it is.
    #[error(transparent)]
    Authority(#[from] AuthorityError),
    /// What is written there is not what the runtime writes.
    #[error(transparent)]
    Malformed(#[from] SessionFormatError),
    /// A snapshot larger than the runtime reads without being asked for by name.
    #[error("a session written before event logs is too large to read automatically")]
    TooLarge,
    /// The conversation log could not be replayed for external admission.
    #[error("the conversation history is unavailable")]
    ConversationHistoryUnavailable,
    /// The directory has metadata but is not yet a conversation session.
    #[error("the session must be migrated before it can be read")]
    MigrationRequired,
}

impl From<ConversationStorageError> for ReadError {
    fn from(error: ConversationStorageError) -> Self {
        match error {
            ConversationStorageError::HistoryUnavailable => Self::ConversationHistoryUnavailable,
            ConversationStorageError::ManifestRead(error) => Self::Authority(AuthorityError::Host(error)),
            ConversationStorageError::ManifestTooLarge | ConversationStorageError::RawStateTooLarge => Self::TooLarge,
            ConversationStorageError::Open(error) => Self::Open(error),
            ConversationStorageError::Marker(error) => Self::Boundary(error.into()),
            _ => Self::Malformed(SessionFormatError::Malformed),
        }
    }
}

impl From<ConversationHistoryError> for ReadError {
    fn from(error: ConversationHistoryError) -> Self {
        match error {
            ConversationHistoryError::Open(error) => Self::Open(error),
            _ => Self::Malformed(SessionFormatError::Malformed),
        }
    }
}

impl SessionStore {
    /// A store over an open sessions directory, for one project.
    ///
    /// The settings reader is here rather than on each call because a session
    /// written before event logs records no preferences of its own, and where
    /// the ones it is read with come from is a property of the machine the runtime is
    /// running on rather than of the session being asked for.
    #[must_use]
    pub fn new(root: SessionsRoot, workspace_root: WorkspaceRoot, settings: Arc<dyn MigrationSettings>) -> Self {
        Self {
            root,
            workspace_root,
            settings,
            resume_page_limit: DEFAULT_RESUME_PAGE_LIMIT,
        }
    }

    /// Whatever this store reads a project's settings through.
    #[must_use]
    pub fn settings(&self) -> &Arc<dyn MigrationSettings> {
        &self.settings
    }

    /// The same store, showing `limit` sessions per page.
    ///
    /// It rides on the store rather than on each call because what sets it is
    /// how tall the screen is, which the code asking for a page does not know.
    #[must_use]
    pub fn showing(mut self, limit: usize) -> Self {
        self.resume_page_limit = limit.max(1);
        self
    }

    /// The sessions directory this store works through.
    #[must_use]
    pub const fn root(&self) -> &SessionsRoot {
        &self.root
    }

    /// The project the runtime was started in.
    #[must_use]
    pub const fn workspace_root(&self) -> &WorkspaceRoot {
        &self.workspace_root
    }

    /// How many sessions one page shows.
    #[must_use]
    pub const fn resume_page_limit(&self) -> usize {
        self.resume_page_limit
    }

    /// One session's own directory, opened without following a name out of the
    /// store.
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::NotFound`] when there is no such session, and
    /// [`SessionOpenError::PathUnsafe`] when the name leads to something that is
    /// not a directory of this store's.
    pub async fn open_session_dir(
        &self,
        session_id: &SessionId,
    ) -> Result<Arc<dyn PrivateDirHandle>, SessionOpenError> {
        let sessions = self.root.require()?;
        open_session_dir(sessions.handle().as_ref(), session_id, OpenMode::ReadOnly).await
    }

    /// Whether the session is a subagent child branch.
    ///
    /// # Errors
    ///
    /// See [`SubagentChildIdentityError`].
    pub async fn load_subagent_child_identity(
        &self,
        session_id: &SessionId,
    ) -> Result<bool, SubagentChildIdentityError> {
        self.root.load_subagent_child_identity(session_id).await
    }

    /// One session as it stands, read without taking it from anybody.
    ///
    /// # Errors
    ///
    /// See [`Self::load_read_only_detail`].
    pub async fn load_read_only(
        &self,
        session_id: &SessionId,
        options: &ResumeOptions,
        host: &SessionHost<'_>,
    ) -> Result<DurableSessionState, ReadError> {
        Ok(self.load_read_only_detail(session_id, options, host).await?.state)
    }

    /// One session, what a list would have shown for it, and how it is stored.
    ///
    /// A session written before event logs is read as the snapshot it is rather
    /// than migrated on the way past: reading is not writing, and a caller that
    /// only wants to look at a session should not change how it is stored.
    ///
    /// # Errors
    ///
    /// [`ReadError::Open`] when there is no such session,
    /// [`ReadError::TooLarge`] when a snapshot is over the ceiling and was not
    /// asked for by name, and [`ReadError::Malformed`] when what is stored is
    /// not a session or is not this one.
    pub async fn load_read_only_detail(
        &self,
        session_id: &SessionId,
        options: &ResumeOptions,
        host: &SessionHost<'_>,
    ) -> Result<ReadOnlyDetail, ReadError> {
        self.load_read_only_detail_with_history_errors(session_id, options, false, host)
            .await
    }

    /// Loads detail with a distinct history error for external admission.
    ///
    /// Supporting-file failures and ordinary read-only loads retain their errors.
    pub async fn load_read_only_admission_detail(
        &self,
        session_id: &SessionId,
        options: &ResumeOptions,
        host: &SessionHost<'_>,
    ) -> Result<ReadOnlyDetail, ReadError> {
        self.load_read_only_detail_with_history_errors(session_id, options, true, host)
            .await
    }

    async fn load_read_only_detail_with_history_errors(
        &self,
        session_id: &SessionId,
        options: &ResumeOptions,
        classify_history_errors: bool,
        host: &SessionHost<'_>,
    ) -> Result<ReadOnlyDetail, ReadError> {
        let dir = self.open_session_dir(session_id).await?;
        let store = PrivateStore::new(Arc::clone(&dir));
        if has_conversation_metadata(&store).await? {
            let state = if classify_history_errors {
                Some(load_conversation_archive_detail_state(&store, session_id, host.tracer).await?)
            } else {
                load_conversation_archive_state_if_present(&store, session_id).await?
            };
            let state = conversation_state_for_reading(state, self.root.display_root(), session_id)?;
            return Ok(ReadOnlyDetail {
                summary: summary_from_state(&state),
                state,
                storage_format: StorageFormat::Conversation,
            });
        }
        match classify_authority(dir.as_ref(), session_id).await? {
            AuthorityClassification::SchemaV3 => {
                let mut state = self
                    .root
                    .load_read_only(session_id, &options.log, host.clock.as_ref(), host.timer, host.cancel)
                    .await?;
                resolve_snapshot_locators(state.history.turns_mut(), self.root.display_root(), session_id)?;
                Ok(ReadOnlyDetail {
                    summary: summary_from_state(&state),
                    state,
                    storage_format: StorageFormat::SchemaV3,
                })
            }
            AuthorityClassification::Legacy => {
                self.load_legacy_read_only_detail(dir.as_ref(), session_id, options)
                    .await
            }
        }
    }

    /// A session still written as one snapshot, read as one.
    ///
    /// The fence is checked twice, once before the snapshot is read and once
    /// after. A migration that starts while this is reading leaves the marker
    /// behind, and the second check is what turns "read a snapshot that is no
    /// longer the session" into a refusal.
    async fn load_legacy_read_only_detail(
        &self,
        dir: &dyn PrivateDirHandle,
        session_id: &SessionId,
        options: &ResumeOptions,
    ) -> Result<ReadOnlyDetail, ReadError> {
        require_authority_fence_absent(dir, session_id).await?;

        let text = self.read_snapshot(dir, options.allow_large_legacy).await?;
        let schema = parse_schema_version(&text)?;
        let legacy = parse_stored_session(&text)?;
        if legacy.id != *session_id {
            return Err(SessionFormatError::Malformed.into());
        }
        require_authority_fence_absent(dir, session_id).await?;

        let preferences = match options.seed_preferences.clone() {
            Some(offered) => offered,
            None => {
                self.settings
                    .for_workspace(
                        MigrationPreferenceSource::PreservedWorkspace.workspace(&legacy, &self.workspace_root),
                    )
                    .await
            }
        };
        let mut state = legacy_to_durable_state(legacy, &self.workspace_root, preferences);
        resolve_snapshot_locators(state.history.turns_mut(), self.root.display_root(), session_id)?;
        Ok(ReadOnlyDetail {
            summary: summary_from_state(&state),
            state,
            storage_format: legacy_storage_format(schema),
        })
    }

    /// The snapshot a legacy session is written as.
    async fn read_snapshot(&self, dir: &dyn PrivateDirHandle, allow_large: bool) -> Result<String, ReadError> {
        let file = crate::log::open_managed_file(dir, MANIFEST_FILE, OpenMode::ReadOnly).await?;
        let size = file.stat().await.map_err(|_| SessionOpenError::NotFound)?.size;
        if !allow_large && size > AUTOMATIC_LEGACY_MAX_BYTES {
            return Err(ReadError::TooLarge);
        }
        let limit = usize::try_from(size).map_err(|_| ReadError::TooLarge)?;
        let bytes = file.read_all(limit).await.map_err(|_| SessionOpenError::NotFound)?;
        String::from_utf8(bytes).map_err(|_| SessionFormatError::Malformed.into())
    }

    /// How many sessions there are and which was written last.
    ///
    /// A cache that is missing, too large, or not one the runtime wrote is no answer
    /// rather than a failure, because it is only ever a shortcut past the scan
    /// that would find out for certain.
    pub async fn read_state_summary(&self, files: &dyn FileSystem) -> Option<StateSummary> {
        let path = layout::summary(self.root.display_root());
        summary_index::read_state_summary(files, &path).await.ok()
    }

    /// The session this project was last in, as its ready pointer names it.
    ///
    /// The project is asked for rather than taken from the store, because a
    /// resume that is about to rebind a session to somewhere else has to read
    /// the pointer of the place it is coming from as well as the one it is
    /// going to. A store with no sessions directory has no pointer, which is
    /// the same answer as a project that has never been resumed.
    ///
    /// # Errors
    ///
    /// See [`read_latest_pointer`].
    pub async fn latest_pointer(&self, workspace_root: &WorkspaceRoot) -> Result<Option<LatestPointer>, LatestError> {
        let Some(sessions) = self.root.sessions() else {
            return Ok(None);
        };
        read_latest_pointer(sessions, workspace_root).await
    }

    /// The session this project's pointer was in the middle of moving to.
    ///
    /// # Errors
    ///
    /// See [`read_pending_latest_session_id`].
    pub async fn pending_latest_session_id(
        &self,
        workspace_root: &WorkspaceRoot,
    ) -> Result<Option<SessionId>, LatestError> {
        let Some(sessions) = self.root.sessions() else {
            return Ok(None);
        };
        read_pending_latest_session_id(sessions, workspace_root).await
    }

    /// Whether the pointer still says what it said when it was read.
    ///
    /// Asked after something slow, by a caller that is about to act on what it read. Anything
    /// other than the same session at the same moment is a no, including a pointer that has
    /// gone and a pointer that will not read: the caller is looking for permission to go ahead,
    /// and every one of those is a reason not to.
    pub async fn latest_pointer_still_matches(&self, workspace_root: &WorkspaceRoot, expected: &LatestPointer) -> bool {
        self.latest_pointer(workspace_root)
            .await
            .ok()
            .flatten()
            .is_some_and(|latest| &latest == expected)
    }

    /// The store's own sessions directory, when there is one to write to.
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::NotFound`] when the store was opened read-only or the
    /// directory is not there.
    pub fn require_writable(&self) -> Result<&PrivateStore, SessionOpenError> {
        self.root.require_writable()
    }
}

/// Which snapshot format a schema version names.
const fn legacy_storage_format(schema: SchemaVersion) -> StorageFormat {
    match schema {
        SchemaVersion::V1 => StorageFormat::LegacyV1,
        SchemaVersion::V2 => StorageFormat::LegacyV2,
    }
}

/// The one name a snapshot of an image may be filed under.
///
/// It is the image that decides the name, so the name is a value the image can be asked for,
/// and comparing it with what was stored is a question that value answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotLeaf(String);

impl SnapshotLeaf {
    /// How many characters of the digest the name carries.
    const DIGEST_PREFIX: usize = 16;

    /// The name `image`'s snapshot must be filed under.
    ///
    /// # Errors
    ///
    /// [`SessionFormatError::Malformed`] when the image was never given a
    /// catalog number, or records no digest, or records something that is not
    /// one.
    pub fn of(image: &ImageAttachment) -> Result<Self, SessionFormatError> {
        let digest = image.snapshot_sha256.as_deref().ok_or(SessionFormatError::Malformed)?;
        if image.id == 0
            || digest.len() != 64
            || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            || digest.bytes().any(|byte| byte.is_ascii_uppercase())
        {
            return Err(SessionFormatError::Malformed);
        }
        Ok(Self(format!(
            "image-{}-{}.bin",
            image.id,
            &digest[..Self::DIGEST_PREFIX]
        )))
    }

    /// The name on its own.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `stored` is this name, written the way a session records it.
    #[must_use]
    pub fn is_written_as(&self, stored: &str) -> bool {
        stored
            .strip_prefix(IMAGE_DIR)
            .and_then(|rest| rest.strip_prefix('/'))
            .is_some_and(|leaf| leaf == self.0)
    }
}

/// What reading a conversation session hands back once its state is loaded:
/// the state with its snapshot paths resolved, or [`ReadError::MigrationRequired`]
/// when the session has no state to read.
///
/// The read-only detail and `doctor` both end a conversation read here, so
/// what counts as readable cannot differ between them.
///
/// # Errors
///
/// [`ReadError::MigrationRequired`] for no state, or the snapshot error
/// [`resolve_snapshot_locators`] reports.
pub(crate) fn conversation_state_for_reading(
    state: Option<DurableSessionState>,
    sessions_dir: &Path,
    session_id: &SessionId,
) -> Result<DurableSessionState, ReadError> {
    let mut state = state.ok_or(ReadError::MigrationRequired)?;
    resolve_snapshot_locators(state.history.turns_mut(), sessions_dir, session_id)?;
    Ok(state)
}

/// Rewrites every snapshotted image in `history` to where it actually is.
///
/// A session records its snapshots relative to its own directory, because a
/// session that is copied or a home directory that moves would otherwise carry
/// paths to nothing. Reading one turns them back into paths, against the
/// directory the session was read from rather than the one it was written in.
///
/// # Errors
///
/// [`SessionFormatError::Malformed`] when a recorded path is not the name the
/// image itself decides, which is the only name the runtime ever writes there.
pub fn resolve_snapshot_locators(
    history: &mut [HistoryTurn],
    sessions_dir: &Path,
    session_id: &SessionId,
) -> Result<(), SessionFormatError> {
    let images_dir = layout::session_dir(sessions_dir, session_id).join(IMAGE_DIR);
    for turn in history {
        let Some(user) = turn.user_mut() else {
            continue;
        };
        for image in &mut user.images {
            let Some(stored) = image.snapshot_path.as_deref() else {
                continue;
            };
            let leaf = SnapshotLeaf::of(image)?;
            if !leaf.is_written_as(stored) {
                return Err(SessionFormatError::Malformed);
            }
            image.snapshot_path = Some(images_dir.join(leaf.as_str()).to_string_lossy().into_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
