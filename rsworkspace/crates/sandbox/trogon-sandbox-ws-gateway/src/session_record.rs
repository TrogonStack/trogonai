use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{ServiceAccountId, TenantId};

use crate::ClockError;

/// What a session token resolves to.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub tenant: TenantId,
    pub service_account: ServiceAccountId,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    pub expires_at: u64,
}

impl SessionRecord {
    pub fn is_expired(&self) -> Result<bool, ClockError> {
        Ok(now_secs()? >= self.expires_at)
    }
}

/// Seconds since the Unix epoch, or an error when the clock reads before it.
pub(crate) fn now_secs() -> Result<u64, ClockError> {
    epoch_secs(SystemTime::now())
}

fn epoch_secs(at: SystemTime) -> Result<u64, ClockError> {
    at.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(ClockError::new)
}

#[cfg(test)]
mod tests;
