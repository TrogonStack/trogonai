//! Waiting for a server to finish starting before a feature call goes out.
//!
//! A feature call on a server that is still connecting, or on one that has not
//! even been offered to the discovery pass yet, would plan against nothing. The
//! wait is bounded by the caller's deadline and give-up flag, and it stops as
//! soon as the server is published or the attempt is refused.

use std::time::Duration;

use trogonai_harness_host::Timer;

use crate::contract::{ConfigSource, WorkspaceAdmission};
use crate::operation_control::{OperationControl, OperationHaltedError};
use crate::server_runtime::server::McpServer;

/// Why a feature call could not wait for the server to finish starting.
#[derive(Debug, thiserror::Error)]
pub enum FeatureStartupError {
    /// The workspace server has not been approved yet.
    #[error("McpWorkspaceApprovalRequired")]
    WorkspaceApprovalRequired,
    /// Somebody gave up on the attempt.
    #[error("McpRequestCancelled")]
    Cancelled,
    /// The attempt ran out of time.
    #[error("McpRequestTimedOut")]
    TimedOut,
}

impl From<OperationHaltedError> for FeatureStartupError {
    fn from(halted: OperationHaltedError) -> Self {
        match halted {
            OperationHaltedError::Cancelled(_) => Self::Cancelled,
            OperationHaltedError::TimedOut => Self::TimedOut,
        }
    }
}

/// Whether a server is still in the startup window a feature call waits through.
#[must_use]
pub fn feature_startup_pending(server: &McpServer, discovering: bool) -> bool {
    server.connecting || (discovering && !server.is_published())
}

/// Waits until `server` is published or the attempt is refused.
///
/// # Errors
///
/// [`FeatureStartupError`] when the server is waiting on workspace approval,
/// when the caller gave up, or when the deadline passed first.
pub async fn await_feature_server(
    server: &McpServer,
    discovering: bool,
    control: OperationControl<'_>,
    timer: &dyn Timer,
    started_ms: i64,
) -> Result<(), FeatureStartupError> {
    if server.config.source == ConfigSource::Workspace
        && server.config.workspace_admission != Some(WorkspaceAdmission::Approved)
    {
        return Err(FeatureStartupError::WorkspaceApprovalRequired);
    }
    while feature_startup_pending(server, discovering) {
        control.check(started_ms)?;
        timer.sleep(Duration::from_millis(5)).await;
    }
    control.check(started_ms)?;
    Ok(())
}

#[cfg(test)]
mod tests;
