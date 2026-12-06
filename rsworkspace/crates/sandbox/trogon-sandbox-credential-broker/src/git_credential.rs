use std::time::SystemTime;

use trogon_sandbox_contract::ShortLivedToken;

/// Credential material for an authorized host relay. It has no wire representation.
#[derive(Debug)]
pub struct GitCredential {
    token: ShortLivedToken,
    pub expires_at: SystemTime,
}

impl GitCredential {
    pub(crate) fn new(token: ShortLivedToken, expires_at: SystemTime) -> Self {
        Self { token, expires_at }
    }

    pub fn expose_secret(&self) -> &str {
        self.token.expose_secret()
    }
}
