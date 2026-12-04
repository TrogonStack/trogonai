//! Which sessions are managed children, and must stay hidden from ordinary lists.

use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_session::log::open_managed_file;
use trogonai_harness_session::log_markers::{MANIFEST_FILE, OpenMode};
use trogonai_harness_session::session_metadata::{
    MAX_SESSION_METADATA_BYTES, SessionMetadataError, decode_session_metadata,
};
use trogonai_harness_session::store::{ReadError, SessionStore};
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_types::SessionId;

mod constants;

use constants::{LEGACY_CONTROL_FILE, MAX_LEGACY_CONTROL_BYTES, OWNER_MARKER_FILE};

/// Why a session's managed-child identity could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ChildVisibilityError {
    /// The subagent branch would not open.
    #[error(transparent)]
    Control(#[from] SubagentControlError),
    /// The session directory would not open.
    #[error(transparent)]
    Open(#[from] trogonai_harness_session::log::SessionOpenError),
    /// The session would not read back.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// The metadata beside the log would not decode.
    #[error(transparent)]
    Metadata(#[from] SessionMetadataError),
    /// The subagent branch would not read back.
    #[error(transparent)]
    ChildStore(#[from] ChildStoreError),
}

/// Whether a session carries an immutable managed-child marker.
///
/// A marker is either the current owner record or a legacy control record that
/// names a parent.
pub async fn has_managed_child_marker(
    sessions: &SessionStore,
    session_id: &SessionId,
) -> Result<bool, ChildVisibilityError> {
    let mut capability = match sessions.open_subagent_control_read_only(session_id).await {
        Ok(capability) => capability,
        Err(SubagentControlError::Open(trogonai_harness_session::log::SessionOpenError::NotFound)) => {
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    Ok(capability_has_managed_child_marker(&mut capability).await?)
}

/// The same check against a hold that is already open.
pub async fn capability_has_managed_child_marker(
    capability: &mut SessionChildCapability,
) -> Result<bool, ChildStoreError> {
    if capability
        .open_file_read_only(
            ManagedChildKind::SubagentControl,
            &ManagedName::new(OWNER_MARKER_FILE).expect("a fixed file name"),
        )
        .await
        .is_ok()
    {
        return Ok(true);
    }

    let legacy = match capability
        .open_file_read_only(
            ManagedChildKind::SubagentControl,
            &ManagedName::new(LEGACY_CONTROL_FILE).expect("a fixed file name"),
        )
        .await
    {
        Ok(file) => file,
        Err(ChildStoreError::NotFound) => return Ok(false),
        Err(error) => return Err(error),
    };
    let bytes = legacy.read_to_end(MAX_LEGACY_CONTROL_BYTES).await?;
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(false);
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Ok(false);
    };
    Ok(value.get("parent_id").and_then(serde_json::Value::as_str).is_some())
}

/// Reads the immutable child-privacy bit from current session metadata.
///
/// Legacy sessions without metadata answer `false`, matching a missing session
/// on the identity read.
pub async fn load_subagent_child_identity(
    sessions: &SessionStore,
    session_id: &SessionId,
) -> Result<bool, ChildVisibilityError> {
    let dir = sessions.open_session_dir(session_id).await?;
    let file = match open_managed_file(dir.as_ref(), MANIFEST_FILE, OpenMode::ReadOnly).await {
        Ok(file) => file,
        Err(trogonai_harness_session::log::SessionOpenError::NotFound) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let size = file.stat().await.map_err(|_| malformed_read())?.size;
    let limit = usize::try_from(size).map_err(|_| malformed_read())?;
    if limit > MAX_SESSION_METADATA_BYTES {
        return Err(SessionMetadataError::TooLarge.into());
    }
    let bytes = file.read_all(limit).await.map_err(|_| malformed_read())?;
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(false);
    };
    let Ok(metadata) = decode_session_metadata(&text) else {
        return Ok(false);
    };
    if metadata.id != *session_id {
        return Ok(false);
    }
    Ok(metadata.subagent_child)
}

fn malformed_read() -> ReadError {
    ReadError::Malformed(trogonai_harness_session::stored_session::SessionFormatError::Malformed)
}

/// Writes the owner marker that hides a session from external resume lists.
///
/// Test scaffolding mirrors `child_state.Store.markChildSession`.
pub async fn mark_child_session(
    sessions: &SessionStore,
    parent_id: &SessionId,
    child_id: &SessionId,
) -> Result<(), ChildVisibilityError> {
    let payload = format!(
        "{{\"schema_version\":1,\"parent_id\":{}}}",
        serde_json::to_string(parent_id.as_str()).expect("a session id is json")
    );
    let mut capability = sessions.open_subagent_control_writable(child_id).await?;
    capability
        .atomic_replace(
            ManagedChildKind::SubagentControl,
            &ManagedName::new(OWNER_MARKER_FILE).expect("a fixed file name"),
            payload.as_bytes(),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
