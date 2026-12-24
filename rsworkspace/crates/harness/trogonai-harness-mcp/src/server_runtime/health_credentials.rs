//! Reading stored credentials before a health snapshot is taken.
//!
//! A health snapshot names what each server would authenticate as if a call went
//! out now. That question is meaningless while discovery is still moving the
//! roster, and it is wrong to read the store before the list has settled.

use trogonai_harness_host::Clock;

use crate::operation_control::OperationHaltedError;
use crate::server_runtime::catalog::DiscoveryState;
use crate::server_runtime::connection::ConnectionControl;
use crate::server_runtime::credential_lifecycle::{
    CredentialError, CredentialLifecycle, StoredCredentialsSlot, load_stored_credentials_from,
};
use crate::server_runtime::server::McpServer;

/// Why stored credentials could not be loaded for a health snapshot.
#[derive(Debug, thiserror::Error)]
pub enum HealthCredentialError {
    /// Servers are still being discovered.
    #[error("McpDiscoveryInProgress")]
    DiscoveryInProgress,
    /// One server's store could not be read.
    #[error(transparent)]
    Stored(#[from] CredentialError),
}

impl From<OperationHaltedError> for HealthCredentialError {
    fn from(halted: OperationHaltedError) -> Self {
        match halted {
            OperationHaltedError::Cancelled(_) | OperationHaltedError::TimedOut => {
                HealthCredentialError::Stored(CredentialError::Halted(halted))
            }
        }
    }
}

/// Reads stored credentials onto every configured server before a snapshot.
///
/// # Errors
///
/// [`HealthCredentialError::DiscoveryInProgress`] while the roster is moving,
/// and otherwise whatever [`load_stored_credentials_from`] refused for one of them.
pub async fn load_stored_credentials_for_health_snapshot(
    servers: &mut [McpServer],
    discovery: DiscoveryState,
    control: &ConnectionControl<'_>,
    clock: &dyn Clock,
    lifecycle: &CredentialLifecycle<'_>,
) -> Result<(), HealthCredentialError> {
    if discovery != DiscoveryState::Idle {
        return Err(HealthCredentialError::DiscoveryInProgress);
    }
    let mut slot = StoredCredentialsSlot::default();
    for server in servers {
        load_stored_credentials_from(server, control, clock, lifecycle, &mut slot).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
