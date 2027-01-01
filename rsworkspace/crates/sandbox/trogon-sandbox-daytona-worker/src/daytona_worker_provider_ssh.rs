use trogon_sandbox_contract::{LeaseError, SshAccess, SshAccessResponse};

use crate::DaytonaWorkerProvider;
use crate::constants::DEFAULT_SSH_ACCESS_MINUTES;

impl DaytonaWorkerProvider {
    /// V2 mints SSH access for the exact requested seconds, or one hour by default.
    pub async fn ssh_access_for_sandbox(&self, sandbox_id: &str, ttl_seconds: Option<u32>) -> SshAccessResponse {
        let seconds = ttl_seconds.unwrap_or(DEFAULT_SSH_ACCESS_MINUTES * 60);
        match self.api.ssh_access_seconds(sandbox_id, seconds).await {
            Ok(grant) => SshAccessResponse::Available(SshAccess {
                host: grant.host,
                port: grant.port,
                user: grant.token,
                command: Some(grant.command),
                expires_at: grant.expires_at,
            }),
            Err(error) => SshAccessResponse::Denied(LeaseError::Backend {
                message: error.to_string(),
            }),
        }
    }
}
