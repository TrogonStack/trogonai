//! ADR 0083 key source for the Broker's read-only Session history.
//!
//! The Broker only reads Session context, so this source opens sealed Session
//! facts and never seals new ones. An open authorizes the exact wrapping keys
//! the stored envelope names, platform share first and optional customer
//! share second, against live Key Custody admission for the `sealing`
//! purpose. Sealing needs the per-series generation registry of ADR 0083
//! Decision 4, which belongs to the Session writer's lease owner, so a seal
//! request fails closed here.

use std::sync::Arc;

use trogon_key_custody::{
    CustodyKeyManagement, DefaultKeyStore, KvProjection, OpenBaoTokenScope, OpenBaoTokenSource, RegistrationStore,
    RepositoryRegistrationReader,
};
use trogon_key_management::{KeyAdmissionView, KeyRef, TenantId};
use trogon_session_store::{
    KeyManagementSealing, SealedSessionFactCodec, SessionDataKeyRef, SessionFactContext, SessionKeyWrap,
    SessionSealingKeySet, SessionSealingKeySource,
};
use trogon_std::ReadFile;

use crate::broker_token_envelope::{
    CurrentTokenSetKey, CustodyTokenSetKeySeries, KeyCustodyTokenSetKeySeries, TenantKeyTierSource, TokenSetKeyHistory,
    TokenSetKeySelectionError,
};

use super::{
    BrokerStartupError, ConfiguredKeyDataPlaneTokens, ConfiguredKeyDataPlaneTransport, NativeConnectorStartup,
};

/// Why a Session sealing key could not be supplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SessionOpenKeyError {
    #[error("the Broker reads Session history and does not seal Session facts")]
    SealNotOwned,
    #[error("the stored Session sealing key reference is invalid")]
    Invalid,
    #[error("the stored Session sealing keys are not authorized for this tenant")]
    Denied,
    #[error("the Session sealing key authority is unavailable")]
    Unavailable,
}

/// Opens sealed Session facts with keys authorized by Key Custody.
#[derive(Clone, Debug)]
pub struct CustodySessionOpenKeys<K> {
    keys: K,
}

impl<K> CustodySessionOpenKeys<K> {
    pub fn new(keys: K) -> Self {
        Self { keys }
    }
}

impl<C, H, T, V> SessionSealingKeySource for CustodySessionOpenKeys<KeyCustodyTokenSetKeySeries<C, H, T, V>>
where
    C: CurrentTokenSetKey,
    H: TokenSetKeyHistory,
    T: TenantKeyTierSource,
    V: KeyAdmissionView,
{
    type Error = SessionOpenKeyError;

    async fn current_key(&self, _context: &SessionFactContext) -> Result<SessionSealingKeySet, Self::Error> {
        Err(SessionOpenKeyError::SealNotOwned)
    }

    async fn stored_key(
        &self,
        context: &SessionFactContext,
        key_ref: &SessionDataKeyRef,
        wraps: &[SessionKeyWrap],
    ) -> Result<SessionSealingKeySet, Self::Error> {
        if key_ref.series() != context.series() {
            return Err(SessionOpenKeyError::Invalid);
        }
        let tenant = TenantId::new(context.tenant()).map_err(|_| SessionOpenKeyError::Invalid)?;
        let stored = wraps
            .iter()
            .map(|wrap| KeyRef::new(wrap.kek_ref()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| SessionOpenKeyError::Invalid)?;
        let keys = self
            .keys
            .authorize_stored_keys(&tenant, &stored)
            .await
            .map_err(map_selection)?;
        SessionSealingKeySet::new(context.series(), key_ref.generation(), keys)
            .map_err(|_| SessionOpenKeyError::Invalid)
    }
}

fn map_selection(error: TokenSetKeySelectionError) -> SessionOpenKeyError {
    match error {
        TokenSetKeySelectionError::Unavailable => SessionOpenKeyError::Unavailable,
        TokenSetKeySelectionError::Denied => SessionOpenKeyError::Denied,
        TokenSetKeySelectionError::UnknownGeneration | TokenSetKeySelectionError::Invalid => {
            SessionOpenKeyError::Invalid
        }
    }
}

/// The Key Custody backed open-only key source wired from configured custody.
pub type ConfiguredSessionOpenKeys = CustodySessionOpenKeys<
    CustodyTokenSetKeySeries<DefaultKeyStore, KvProjection, RepositoryRegistrationReader<RegistrationStore>>,
>;

/// The authenticated Session fact codec for the configured Session history.
pub type ConfiguredSessionFactCodec = SealedSessionFactCodec<
    KeyManagementSealing<
        ConfiguredSessionOpenKeys,
        CustodyKeyManagement<ConfiguredKeyDataPlaneTransport, ConfiguredKeyDataPlaneTokens>,
    >,
>;

impl NativeConnectorStartup {
    /// Opens the authenticated fact codec for the configured Session history.
    ///
    /// Keys come from the configured Key Custody data-plane identity, and the
    /// codec binds every fact to the configured tenant and Session stream.
    pub async fn open_configured_session_codec(
        &self,
        fs: Arc<dyn ReadFile + Send + Sync>,
    ) -> Result<ConfiguredSessionFactCodec, BrokerStartupError> {
        let history = self.config.ready_session_history()?;
        let (transport, tokens, timeout) = self.configured_data_plane(fs)?;
        if tokens.scope() != OpenBaoTokenScope::DataPlane {
            return Err(BrokerStartupError::KeyCustodyTokenScope);
        }
        let custody = self.open_key_custody().await?;
        let keys = CustodySessionOpenKeys::new(CustodyTokenSetKeySeries::from_custody(
            custody.default_keys(),
            custody.admission(),
        ));
        let sealing = KeyManagementSealing::new(keys, custody.key_management(transport, tokens, timeout));
        SealedSessionFactCodec::new(sealing, history.tenant.as_str(), history.stream_name())
            .map_err(BrokerStartupError::SessionSealing)
    }
}

#[cfg(test)]
mod tests;
