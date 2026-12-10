use std::fmt;

use super::text::{TextFieldError, bounded_text};
use crate::constants::TENANT_ACCOUNT_MAX_LEN;

/// The tenant account an import belongs to. The host supplies it from the
/// account the command arrived on; it is never read from a payload.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TenantAccount(String);

impl TenantAccount {
    pub fn new(value: impl Into<String>) -> Result<Self, TextFieldError> {
        bounded_text("tenant account", value, TENANT_ACCOUNT_MAX_LEN).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TenantAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
