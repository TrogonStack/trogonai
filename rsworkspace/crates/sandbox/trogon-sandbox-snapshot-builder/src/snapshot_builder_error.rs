use tokio::task::JoinError;
use trogon_sandbox_broker::snapshot_accounting::SnapshotAccountingError;
use trogon_sandbox_broker::snapshot_capture_status::SnapshotCaptureStatusError;
use trogon_sandbox_broker::snapshot_tag::{SnapshotTagAuditError, SnapshotTagStoreError};
use trogon_sandbox_protocol::NatsConnectError as ConnectError;

use crate::{ReleaseStreamError, SnapshotKvError, TagRecoveryError};

/// Why the builder could not start or had to stop.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotBuilderError {
    #[error("failed to connect to NATS at {url}: {source}")]
    Connect {
        url: String,
        #[source]
        source: ConnectError,
    },
    #[error(transparent)]
    Kv(#[from] SnapshotKvError),
    #[error("snapshot tag audit unavailable: {0}")]
    TagAudit(#[from] SnapshotTagAuditError),
    #[error("snapshot tag store unavailable: {0}")]
    TagStore(#[from] SnapshotTagStoreError),
    #[error(transparent)]
    Accounting(#[from] SnapshotAccountingError),
    #[error("snapshot capture status store unavailable: {0}")]
    CaptureStatus(#[from] SnapshotCaptureStatusError),
    #[error(transparent)]
    Releases(#[from] ReleaseStreamError),
    #[error(transparent)]
    Recovery(#[from] TagRecoveryError),
    #[error("snapshot tag recovery task failed: {0}")]
    RecoveryTask(#[from] JoinError),
}
