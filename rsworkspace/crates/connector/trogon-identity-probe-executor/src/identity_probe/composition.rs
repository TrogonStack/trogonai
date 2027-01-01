//! Production composition for the trusted identity-probe worker.
//!
//! The worker exchange owns only `ResolveForTrustedUse` and
//! `FingerprintAccountIdentity` under its registered worker route. The
//! authoritative receipt read stays on the separate connections-service
//! client. Authority and audit remain owner-supplied ports.

use trogon_connector_control::authorization_attempts::{
    AccountIdentity, IdentityError, IdentityProbeRequest, NatsAccountIdentityReceipts, NatsSecretExchangeClient,
    ProbedIdentity,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use trogonai_secrets_exchange_proto::v1alpha1::AccountIdentityReceipt;

use super::executor::IdentityProbeExecutor;
use super::nats::NatsIdentityProbeExchange;
use super::ports::{IdentityProbeAudit, IdentityProbeAuthority, IdentityProviderTransport, IdentityReceiptReader};
use super::worker::IdentityProbeWorker;

/// Connections-service-only authoritative receipt reader.
///
/// The wrapped control client performs `GetAccountIdentityReceipt` on the
/// registered connections-service route. It is deliberately a different type
/// from the probe worker's exchange, which has no receipt operation.
#[derive(Clone)]
pub struct ConnectionsServiceIdentityReceipts {
    inner: NatsAccountIdentityReceipts,
}

impl ConnectionsServiceIdentityReceipts {
    pub fn new(receipts: NatsAccountIdentityReceipts) -> Self {
        Self { inner: receipts }
    }

    pub fn from_exchange(exchange: NatsSecretExchangeClient) -> Self {
        Self::new(NatsAccountIdentityReceipts::new(exchange))
    }
}

impl IdentityReceiptReader for ConnectionsServiceIdentityReceipts {
    async fn receipt(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<Option<AccountIdentityReceipt>, IdentityError> {
        AccountIdentity::receipt(&self.inner, attempt_ref, staged_bundle_ref, correlation_id).await
    }
}

/// The normal NATS composition of the trusted identity-probe executor.
///
/// `worker_exchange` must be connected with the registered probe worker's
/// credentials and scoped inbox. `connections_service` must be the registered
/// connections-service exchange. The two clients are never interchangeable.
pub struct NatsIdentityProbeExecutor<A, U, P> {
    inner: IdentityProbeExecutor<
        A,
        U,
        NatsIdentityProbeExchange,
        P,
        NatsIdentityProbeExchange,
        ConnectionsServiceIdentityReceipts,
    >,
}

impl<A, U, P> NatsIdentityProbeExecutor<A, U, P>
where
    A: IdentityProbeAuthority,
    U: IdentityProbeAudit,
    P: IdentityProviderTransport,
{
    pub fn new(
        worker: IdentityProbeWorker,
        authority: A,
        audit: U,
        provider: P,
        worker_exchange: NatsIdentityProbeExchange,
        connections_service: NatsSecretExchangeClient,
    ) -> Self {
        let receipts = ConnectionsServiceIdentityReceipts::from_exchange(connections_service);
        Self {
            inner: IdentityProbeExecutor::new(
                worker,
                authority,
                audit,
                worker_exchange.clone(),
                provider,
                worker_exchange,
                receipts,
            ),
        }
    }

    #[must_use]
    pub fn with_clock(self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            inner: self.inner.with_clock(clock),
        }
    }

    pub fn worker_public_key(&self) -> String {
        self.inner.worker_public_key()
    }
}

impl<A, U, P> AccountIdentity for NatsIdentityProbeExecutor<A, U, P>
where
    A: IdentityProbeAuthority,
    U: IdentityProbeAudit,
    P: IdentityProviderTransport,
{
    async fn probe(&self, request: IdentityProbeRequest) -> Result<ProbedIdentity, IdentityError> {
        self.inner.probe(request).await
    }

    async fn receipt(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<Option<AccountIdentityReceipt>, IdentityError> {
        AccountIdentity::receipt(&self.inner, attempt_ref, staged_bundle_ref, correlation_id).await
    }
}

#[cfg(test)]
mod tests;
