//! What a session's subagents are being told, opened on its own.
//!
//! Starting a subagent needs two things from the session it belongs to: a hold
//! on the one branch its records live in, and the little that goes into the
//! record itself. Neither wants the transcript, so neither reads it. What is
//! opened here can never reach the log or any other branch, and the session it
//! belongs to stays where it is: nothing here takes it.

use std::sync::Arc;

use trogonai_harness_host::PrivateStore;
use trogonai_harness_types::SessionId;

use crate::authority::event_file_stat;
use crate::authority::{AuthorityError, read_optional_session_file};
use crate::child_store::{ChildStoreError, Mode, SessionChildCapability};
use crate::discovery::{CandidateError, classify_read_only_candidate, read_conversation_metadata};
use crate::durable_state::DurableSessionPreferences;
use crate::layout;
use crate::log::SessionOpenError;
use crate::log_markers::{EVENTS_FILE, MANIFEST_FILE, OpenMode};
use crate::projection::EventFileKind;
use crate::projection::{MANIFEST_MAX_BYTES, ProjectionError, decode_manifest};
use crate::session_metadata::{MAX_SESSION_METADATA_BYTES, SessionMetadataError, decode_session_metadata};
use crate::store::{ReadError, SessionStore};
use crate::store_types::{ResumeOptions, StorageFormat};
use crate::writable::SessionHost;

/// What a hold on one session's subagent records could not be given for.
#[derive(Debug, thiserror::Error)]
pub enum SubagentControlError {
    /// There is no such session, or it is not one anybody may read.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// The directory holds no session of that name anybody may read.
    #[error(transparent)]
    Candidate(#[from] CandidateError),
    /// The branch would not open, or the session's directory is not private.
    #[error(transparent)]
    ChildStore(#[from] ChildStoreError),
    /// The store was opened read-only and a writable hold was asked for.
    #[error("this store was not opened for writing")]
    StoreUnavailable,
}

/// What the little a subagent's record starts from could not be read for.
#[derive(Debug, thiserror::Error)]
pub enum SubagentBootstrapError {
    /// There is no such session, or it is not one anybody may read.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// The directory holds no session of that name anybody may read.
    #[error(transparent)]
    Candidate(#[from] CandidateError),
    /// The manifest beside the log would not be read back.
    #[error(transparent)]
    Manifest(#[from] ProjectionError),
    /// The manifest names another session than the directory it is in.
    #[error("the session's manifest names another session")]
    NotThisSession,
}

/// The little that goes into a subagent's record about the session it serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentBootstrapMetadata {
    /// What to call the session the subagent belongs to.
    pub name: String,
    /// What the subagent's own turns are sent as.
    pub preferences: DurableSessionPreferences,
}

impl SessionStore {
    /// A hold on everything one session keeps beside its log, read-only.
    ///
    /// The session is read back the whole way first, because this answers for a
    /// session id nobody has vouched for yet and a directory that will not read
    /// as a session is not one whose branches anybody may look in.
    ///
    /// # Errors
    ///
    /// See [`ReadError`] and [`ChildStoreError`].
    pub async fn open_child_capability_read_only(
        &self,
        session_id: &SessionId,
        host: &SessionHost<'_>,
    ) -> Result<SessionChildCapability, OpenChildCapabilityError> {
        self.load_read_only_detail(session_id, &ResumeOptions::default(), host)
            .await?;
        Ok(self.open_listed_child_capability_read_only(session_id).await?)
    }

    /// A hold on the branches of a session some other read already vouched for.
    ///
    /// # Errors
    ///
    /// See [`SubagentControlError`].
    pub async fn open_listed_child_capability_read_only(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionChildCapability, SubagentControlError> {
        let dir = self.open_session_dir(session_id).await?;
        Ok(SessionChildCapability::init(dir, self.display_path(session_id), Mode::ReadOnly).await?)
    }

    /// A hold good only for reading what this session's subagents are told.
    ///
    /// # Errors
    ///
    /// See [`SubagentControlError`].
    pub async fn open_subagent_control_read_only(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionChildCapability, SubagentControlError> {
        self.open_subagent_control(session_id, Mode::ReadOnly).await
    }

    /// A hold good only for writing what this session's subagents are told.
    ///
    /// This is never authority over the session: it cannot reach the transcript
    /// or any other branch, and it does not take the session's lock.
    ///
    /// # Errors
    ///
    /// See [`SubagentControlError`].
    pub async fn open_subagent_control_writable(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionChildCapability, SubagentControlError> {
        if !matches!(self.root().mode(), OpenMode::Writable) {
            return Err(SubagentControlError::StoreUnavailable);
        }
        self.open_subagent_control(session_id, Mode::Writable).await
    }

    async fn open_subagent_control(
        &self,
        session_id: &SessionId,
        mode: Mode,
    ) -> Result<SessionChildCapability, SubagentControlError> {
        let dir = self.open_session_dir(session_id).await?;
        let store = PrivateStore::new(Arc::clone(&dir));
        validate_subagent_control_session(&store, session_id).await?;
        Ok(SessionChildCapability::init_subagent_control(dir, self.display_path(session_id), mode).await?)
    }

    /// What a subagent's record starts from, without reading the transcript.
    ///
    /// A session in the current format says what its turns are sent as in the
    /// manifest beside its log, which is one small read. A session written by
    /// an older runtime says nothing about it, so the merged configuration for the
    /// project it names is the answer, which is what a person would expect.
    ///
    /// # Errors
    ///
    /// See [`SubagentBootstrapError`].
    pub async fn load_subagent_bootstrap_metadata(
        &self,
        session_id: &SessionId,
    ) -> Result<SubagentBootstrapMetadata, SubagentBootstrapError> {
        let dir = self.open_session_dir(session_id).await?;
        let store = PrivateStore::new(Arc::clone(&dir));
        let candidate = classify_read_only_candidate(&store, session_id).await?;
        let name = candidate
            .summary
            .title
            .unwrap_or_else(|| session_id.as_str().to_owned());
        let preferences = match candidate.storage {
            StorageFormat::Conversation => conversation_preferences(&store, session_id).await?,
            StorageFormat::SchemaV3 => manifest_preferences(&store, session_id).await?,
            StorageFormat::LegacyV1 | StorageFormat::LegacyV2 => {
                let workspace_root = candidate
                    .summary
                    .workspace_root
                    .as_ref()
                    .unwrap_or_else(|| self.workspace_root());
                self.settings().for_workspace(workspace_root).await
            }
        };
        Ok(SubagentBootstrapMetadata { name, preferences })
    }

    fn display_path(&self, session_id: &SessionId) -> String {
        layout::session_dir(self.root().display_root(), session_id)
            .to_string_lossy()
            .into_owned()
    }
}

/// Whether a session may expose its subagent-control branch.
async fn validate_subagent_control_session(
    session_dir: &PrivateStore,
    session_id: &SessionId,
) -> Result<(), SubagentControlError> {
    if let Some(metadata) = read_conversation_metadata(session_dir).await? {
        if &metadata.id != session_id {
            return Err(SubagentControlError::Candidate(AuthorityError::Malformed.into()));
        }
        let stat = event_file_stat(session_dir.handle().as_ref(), EVENTS_FILE)
            .await
            .map_err(|_| SubagentControlError::Open(SessionOpenError::PathUnsafe))?;
        if stat.kind != EventFileKind::Regular || stat.link_count != 1 {
            return Err(SubagentControlError::Open(SessionOpenError::PathUnsafe));
        }
        return Ok(());
    }
    classify_read_only_candidate(session_dir, session_id)
        .await
        .map(|_| ())
        .map_err(SubagentControlError::from)
}

/// What a conversation-format session says its turns are sent as.
async fn conversation_preferences(
    session_dir: &PrivateStore,
    session_id: &SessionId,
) -> Result<DurableSessionPreferences, SubagentBootstrapError> {
    let Some(bytes) =
        read_optional_session_file(session_dir.handle().as_ref(), MANIFEST_FILE, MAX_SESSION_METADATA_BYTES)
            .await
            .map_err(CandidateError::from)?
    else {
        return Err(SubagentBootstrapError::Open(SessionOpenError::NotFound));
    };
    let text = String::from_utf8(bytes).map_err(|_| SubagentBootstrapError::NotThisSession)?;
    let metadata = decode_session_metadata(&text).map_err(|error| match error {
        SessionMetadataError::TooLarge | SessionMetadataError::Invalid => {
            SubagentBootstrapError::Manifest(ProjectionError::ManifestTooLarge)
        }
        SessionMetadataError::UnsupportedSchema => SubagentBootstrapError::NotThisSession,
    })?;
    if &metadata.id != session_id {
        return Err(SubagentBootstrapError::NotThisSession);
    }
    Ok(DurableSessionPreferences {
        provider: None,
        service_tier: metadata.service_tier,
        model: metadata.model,
        effort: metadata.effort,
        fast_mode: metadata.fast_mode,
    })
}

/// What a session in the current format says its turns are sent as.
async fn manifest_preferences(
    session_dir: &PrivateStore,
    session_id: &SessionId,
) -> Result<DurableSessionPreferences, SubagentBootstrapError> {
    let Some(bytes) = read_optional_session_file(session_dir.handle().as_ref(), MANIFEST_FILE, MANIFEST_MAX_BYTES)
        .await
        .map_err(CandidateError::from)?
    else {
        return Err(SubagentBootstrapError::Open(SessionOpenError::NotFound));
    };
    let text = String::from_utf8(bytes).map_err(|_| ProjectionError::ManifestTooLarge)?;
    let manifest = decode_manifest(&text)?;
    if &manifest.id != session_id {
        return Err(SubagentBootstrapError::NotThisSession);
    }
    Ok(manifest.preferences)
}

/// What a hold on a session nobody has vouched for could not be given for.
#[derive(Debug, thiserror::Error)]
pub enum OpenChildCapabilityError {
    /// The session would not read back.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// The branch would not open.
    #[error(transparent)]
    Control(#[from] SubagentControlError),
}

#[cfg(test)]
#[path = "subagent_control_tests.rs"]
mod tests;
