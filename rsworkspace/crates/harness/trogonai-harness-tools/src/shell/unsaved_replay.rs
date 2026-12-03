//! The replay store a shell with no session behind it runs with.

use async_trait::async_trait;
use trogonai_harness_tooling::command_replay::{ReplaySpoolFile, ReplaySpoolStore, SpoolError};
use trogonai_harness_types::ArtifactHandle;

mod constants;
use constants::UNSAVED_REPLAY;

/// Saves nothing, so a result never names saved output nothing can read back.
///
/// Without a store of its own, the managed runtime would keep each command's
/// output in memory under a handle `read_tool_result` cannot open.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct UnsavedReplay;

#[async_trait]
impl ReplaySpoolStore for UnsavedReplay {
    async fn create_spool(&self) -> Result<(ArtifactHandle, Box<dyn ReplaySpoolFile>), SpoolError> {
        Err(SpoolError::Refused(UNSAVED_REPLAY.to_owned()))
    }

    async fn open_spool(&self, _handle: &ArtifactHandle) -> Result<Box<dyn ReplaySpoolFile>, SpoolError> {
        Err(SpoolError::NotFound)
    }

    async fn rename(&self, _from: &ArtifactHandle, _to: &ArtifactHandle) -> Result<(), SpoolError> {
        Err(SpoolError::NotFound)
    }

    async fn delete(&self, _handle: &ArtifactHandle) -> Result<(), SpoolError> {
        Err(SpoolError::NotFound)
    }

    async fn has_indeterminate_entry(&self, _handle: &ArtifactHandle) -> bool {
        false
    }
}
