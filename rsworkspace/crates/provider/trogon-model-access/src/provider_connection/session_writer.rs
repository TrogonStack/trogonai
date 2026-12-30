//! Dedicated Session lease connection for a supervised execution owner.
//! Journal keys and the Broker's read-only history access are independent.

use std::sync::Arc;

use async_nats::jetstream;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_nats::{NatsAuth, NatsConfig, NatsTls, connect_once_with_inbox_prefix};
use trogon_secrets_client::{
    SESSION_EVENTS_STORE, SessionInvalidationWatermark, SessionLeaseClient, SessionLeaseClientConfig,
};
use trogon_session_store::{
    LeasedSessionFactCodec, SessionKey, SessionNativeError, SessionSealingConfigError, SessionStreamProfile,
};
use trogon_std::time::SystemClock;

use super::constants::NATS_TIMEOUT;
use super::validation::session::{SupervisedSession, SupervisedSessionScope};

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum ManagedSessionWriterError {
    #[error("managed Session writer requires authenticated TLS")]
    Unauthenticated,
    #[error("managed Session writer inbox prefix is invalid")]
    Inbox,
    #[error("managed Session writer could not connect")]
    Connection,
    #[error("managed Session writer requires seal permission")]
    PermissionDenied,
    #[error("managed Session writer does not match the execution owner and stream")]
    Scope,
    #[error("managed Session writer has no live invalidation watch for the tenant")]
    Watch,
    #[error(transparent)]
    Series(#[from] SessionSealingConfigError),
    #[error(transparent)]
    Storage(#[from] SessionNativeError),
}

pub type ManagedSessionFactCodec<W> =
    LeasedSessionFactCodec<SessionLeaseClient<async_nats::Client, SystemClock, Arc<W>>>;

/// Attach only through a dedicated authenticated connection. The watch
/// belongs to the trusted monitor and remains live for the owner's lifetime.
pub struct ManagedSessionWriter<W> {
    codec: Arc<ManagedSessionFactCodec<W>>,
    watch: Arc<W>,
}

impl<W: SessionInvalidationWatermark> ManagedSessionWriter<W> {
    /// Use the boot-pinned issuer and a holder from the caught-up Session watch.
    pub async fn connect(
        nats: &NatsConfig,
        config: SessionLeaseClientConfig,
        invalidations: W,
    ) -> Result<Self, ManagedSessionWriterError> {
        if !config.permission().allows_seal() {
            return Err(ManagedSessionWriterError::PermissionDenied);
        }
        require_authenticated(nats)?;
        let prefix = config.inbox_prefix().map_err(|_| ManagedSessionWriterError::Inbox)?;
        let tenant = config.tenant().as_str().to_owned();
        let connection = connect_once_with_inbox_prefix(nats, nats.auth.clone(), NATS_TIMEOUT, &prefix)
            .await
            .map_err(|_| ManagedSessionWriterError::Connection)?;
        let watch = Arc::new(invalidations);
        let client = SessionLeaseClient::new(connection, SystemClock, config, watch.clone());
        let codec = Arc::new(LeasedSessionFactCodec::new(client, tenant, SESSION_EVENTS_STORE)?);
        let writer = Self { codec, watch };
        writer.check_watch()?;
        Ok(writer)
    }

    fn check_watch(&self) -> Result<(), ManagedSessionWriterError> {
        self.watch
            .applied_revision(&self.codec.authority().series())
            .map(|_| ())
            .ok_or(ManagedSessionWriterError::Watch)
    }

    /// The owner supplies independently authorized Session storage and plan
    /// readers. Opening a writer cannot create a Session or grant admission.
    pub async fn open<O>(
        &self,
        scope: SupervisedSessionScope,
        profile: &SessionStreamProfile,
        js: jetstream::Context,
        snapshots: &str,
        owners: Arc<O>,
    ) -> Result<
        SupervisedSession<
            impl StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static + use<O, W>,
            O,
            ManagedSessionFactCodec<W>,
        >,
        ManagedSessionWriterError,
    > {
        check_scope(self.codec.authority().config(), &scope, profile)?;
        self.check_watch()?;
        let session = scope.open(profile, js, snapshots, owners, self.codec.clone()).await?;
        self.check_watch()?;
        Ok(session)
    }
}

fn check_scope(
    config: &SessionLeaseClientConfig,
    scope: &SupervisedSessionScope,
    profile: &SessionStreamProfile,
) -> Result<(), ManagedSessionWriterError> {
    if config.tenant() != &scope.tenant
        || config.runtime_service().principal() != &scope.caller
        || scope.key.namespace() != profile.namespace()
        || profile.stream_name() != SESSION_EVENTS_STORE
    {
        return Err(ManagedSessionWriterError::Scope);
    }
    Ok(())
}

pub(super) fn require_authenticated(nats: &NatsConfig) -> Result<(), ManagedSessionWriterError> {
    let Ok(NatsTls::Enabled { client_cert, .. }) = &nats.tls else {
        return Err(ManagedSessionWriterError::Unauthenticated);
    };
    if matches!(nats.auth, NatsAuth::None) && client_cert.is_none() {
        return Err(ManagedSessionWriterError::Unauthenticated);
    }
    Ok(())
}
