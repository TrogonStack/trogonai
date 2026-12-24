//! The previous interactive exit's shutdown breakdown, kept for the next `/trace`.

use trogonai_harness_core::trace_report::{LAST_SHUTDOWN_REPORT_MAX_BYTES, PersistedShutdownReport};
use trogonai_harness_host::{DurableError, LeafName, PrivateStore};
use trogonai_harness_types::Profile;

/// The profile's private diagnostics, reached without following links.
#[derive(Clone)]
pub(crate) struct ShutdownReportStore {
    home: PrivateStore,
}

impl ShutdownReportStore {
    /// The store under a profile's private home directory.
    pub(crate) fn new(home: PrivateStore) -> Self {
        Self { home }
    }

    /// Replaces the recorded report, whole or not at all.
    pub(crate) async fn record(&self, report: &str) -> Result<(), DurableError> {
        self.home
            .child(&self.home.profile_directory())
            .await?
            .child(&leaf(Profile::DIAGNOSTICS_DIR)?)
            .await?
            .replace(&leaf(Profile::LAST_SHUTDOWN_FILE)?, report.as_bytes())
            .await
    }

    /// The recorded report, if one is there, fits the bound and is reached
    /// without a link. Reading creates nothing.
    pub(crate) async fn previous(&self) -> Option<PersistedShutdownReport> {
        let profile = self.home.existing_child(&self.home.profile_directory()).await.ok()??;
        let diagnostics = profile
            .existing_child(&leaf(Profile::DIAGNOSTICS_DIR).ok()?)
            .await
            .ok()??;
        let file = diagnostics
            .handle()
            .open_child_file(&leaf(Profile::LAST_SHUTDOWN_FILE).ok()?)
            .await
            .ok()??;
        let bytes = file.read_all(LAST_SHUTDOWN_REPORT_MAX_BYTES).await.ok()?;
        PersistedShutdownReport::from_read(&bytes)
    }
}

/// A profile name as one path component; a name that is not one is a path
/// this store cannot safely write.
fn leaf(name: &'static str) -> Result<LeafName, DurableError> {
    LeafName::new(name).map_err(|_| DurableError::PathUnsafe)
}

#[cfg(test)]
mod tests;
