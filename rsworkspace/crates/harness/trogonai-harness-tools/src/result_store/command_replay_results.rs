use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_tooling::command_replay::{SPOOL_SUFFIX, frames};
use trogonai_harness_types::{ArtifactHandle, ContentHash};

use super::{ResultHandle, ResultStoreError, STORED_TEXT_MAX_BYTES};

pub(crate) fn is_command_handle(handle: &str) -> bool {
    (handle.starts_with(crate::session_replay::NAME_PREFIX) || handle.starts_with("trogonai-command-replay-"))
        && ArtifactHandle::new(handle, SPOOL_SUFFIX).is_ok_and(|handle| handle.digest_hex().is_some())
}

pub(crate) async fn read(
    capability: &mut SessionChildCapability,
    handle: &ResultHandle,
) -> Result<String, ResultStoreError> {
    let artifact =
        ArtifactHandle::new(handle.as_str(), SPOOL_SUFFIX).map_err(|_| ResultStoreError::InvalidCommandReplay)?;
    let file = capability
        .open_file_read_only(ManagedChildKind::CommandArtifacts, &ManagedName::new(handle.as_str())?)
        .await
        .map_err(super::missing_is_missing)?;
    let bytes = file.read_to_end(STORED_TEXT_MAX_BYTES).await?;
    if !artifact.matches_digest(&ContentHash::of(&bytes)) {
        return Err(ResultStoreError::CommandReplayChanged);
    }
    let mut output = Vec::new();
    for frame in frames(&bytes).map_err(|_| ResultStoreError::InvalidCommandReplay)? {
        let frame = frame.map_err(|_| ResultStoreError::InvalidCommandReplay)?;
        output.extend_from_slice(frame.payload);
    }
    String::from_utf8(output).map_err(|_| ResultStoreError::NotText)
}
