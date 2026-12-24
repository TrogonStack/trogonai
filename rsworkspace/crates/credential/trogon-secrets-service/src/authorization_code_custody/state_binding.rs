use trogon_std::SecretString;

use crate::TenantAccount;
use crate::oauth_state::OAuthStateKeyRingAdapter;

use super::{AdmittedAuthorizationCodeExchange, ExchangeStateBinder, StateBindError};

/// Verifies exchange state with the same tenant-scoped ring used to sign
/// consent. Startup supplies the NATS account associated with that ring.
pub struct OAuthExchangeStateBinder {
    tenant: TenantAccount,
    ring: OAuthStateKeyRingAdapter,
}

impl OAuthExchangeStateBinder {
    pub fn new(tenant: TenantAccount, ring: OAuthStateKeyRingAdapter) -> Self {
        Self { tenant, ring }
    }
}

impl ExchangeStateBinder for OAuthExchangeStateBinder {
    async fn bind(
        &self,
        exchange: &AdmittedAuthorizationCodeExchange,
        state: &SecretString,
    ) -> Result<(), StateBindError> {
        if exchange.caller().tenant() != &self.tenant {
            return Err(StateBindError::Denied);
        }
        let attempt = exchange.attempt();
        let callback = attempt.callback.as_option().ok_or(StateBindError::Denied)?;
        let uri = exchange.redirect_uri().ok_or(StateBindError::Denied)?;
        let url = url::Url::parse(uri).map_err(|_| StateBindError::Denied)?;
        let host = url.host_str().ok_or(StateBindError::Denied)?;
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        let verified = self
            .ring
            .verify(state.as_str())
            .map_err(|_| StateBindError::Unavailable)?
            .ok_or(StateBindError::Denied)?;
        if attempt.attempt_id.as_option() != Some(&verified.attempt_id)
            || attempt.expires_at.as_option() != Some(&verified.expires_at)
            || callback.state_nonce_id.as_option() != Some(&verified.nonce_id)
            || callback.state_signing_version.as_option() != Some(&verified.signing_key_version)
            || verified.audience.callback_host != authority
        {
            return Err(StateBindError::Denied);
        }
        Ok(())
    }
}
