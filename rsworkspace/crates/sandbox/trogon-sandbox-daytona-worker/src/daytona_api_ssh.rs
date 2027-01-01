use crate::sandbox_access_token::Operation;
use crate::shell::quote;
use crate::{DaytonaApi, DaytonaApiError, DaytonaSshGrant};

fn unavailable() -> DaytonaApiError {
    DaytonaApiError::Transport("missing or invalid SSH gateway".to_owned())
}

impl DaytonaApi {
    /// Mints a token for Daytona's SSH gateway that opens `id` for `minutes` minutes.
    pub async fn ssh_access(&self, id: &str, minutes: u32) -> Result<DaytonaSshGrant, DaytonaApiError> {
        self.ssh_access_seconds(id, minutes.saturating_mul(60)).await
    }

    pub(crate) async fn ssh_access_seconds(&self, id: &str, seconds: u32) -> Result<DaytonaSshGrant, DaytonaApiError> {
        let sandbox = self.get_sandbox(id).await?;
        let host = sandbox.ssh_gateway_host.ok_or_else(unavailable)?;
        let port = sandbox
            .ssh_gateway_port
            .filter(|port| *port != 0)
            .ok_or_else(unavailable)?;
        if sandbox.id != id
            || host.is_empty()
            || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
        {
            return Err(unavailable());
        }
        let access = self.mint_access(id, Operation::Ssh, Some(seconds)).await?;
        let token = format!("{id}#{}", access.value);
        let command = format!("ssh -p {port} {}", quote(&format!("{token}@{host}")));
        Ok(DaytonaSshGrant {
            host,
            port,
            token,
            command,
            expires_at: Some(u64::try_from(access.expires_at).map_err(|_| unavailable())?),
        })
    }
}
