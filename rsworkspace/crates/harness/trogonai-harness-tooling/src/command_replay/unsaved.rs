//! The replay store a run with no session behind it is given.

use async_trait::async_trait;
use trogonai_harness_types::ArtifactHandle;

use super::constants::UNSAVED_REPLAY;
use super::{ReplaySpoolFile, ReplaySpoolStore, SpoolError};

/// Saves nothing, so a result never names saved output nothing can read back.
///
/// A run with no session to keep its output in is handed this store: its
/// result says the full output was not saved instead of naming a handle that
/// `read_tool_result` could never open.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsavedReplay;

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
