use std::future::Future;
use std::time::SystemTime;

use trogonai_proto::connections::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_proto::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef, ConnectorReleaseRef, Issuer,
};
use trogonai_proto::secrets::exchange::v1alpha1::{
    AccountIdentityReceipt, FingerprintAccountIdentityRequest, ResolveForTrustedUseRequest, SealedAccess,
};
use trogonai_proto::secrets::v1alpha1::SecretVersionRef;

use super::profile::{IdentityGet, IdentityQuery};
use trogon_connector_control::authorization_attempts::{AccountIdentity, IdentityError, IdentityProbeRequest};

/// Non-secret attribution derived from the authoritative attempt and its target.
#[derive(Clone, Debug, PartialEq)]
pub struct IdentityProbeAuditContext {
    pub tenant: trogonai_proto::hierarchy::v1alpha1::NodeId,
    pub initiating_principal: trogonai_proto::connections::types::v1alpha1::PrincipalId,
    pub connection_id: trogonai_proto::connections::types::v1alpha1::ConnectionId,
}

/// Live facts for one registered identity-probe worker and its exact attempt.
///
/// Implementations must derive these from authoritative worker, attempt,
/// release and stage state. The executor still compares every field to the
/// caller's request and to the reviewed release bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthorizedIdentityProbe {
    pub worker_id: String,
    pub worker_xkey: String,
    pub audit: IdentityProbeAuditContext,
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub connector_release: ConnectorRelease,
    pub issuer: Issuer,
    pub correlation_id: AuditCorrelationId,
    pub stage_written_at: SystemTime,
    pub attempt_expires_at: SystemTime,
}

/// Authority owner for the worker registration and exact attempt/stage.
pub trait IdentityProbeAuthority: Send + Sync + 'static {
    fn authorize(
        &self,
        request: &IdentityProbeRequest,
    ) -> impl Future<Output = Result<AuthorizedIdentityProbe, IdentityError>> + Send;
}

/// The non-secret audit record that must be durably accepted before resolve.
#[derive(Clone, Debug, PartialEq)]
pub struct IdentityProbeAuditRequest {
    pub context: IdentityProbeAuditContext,
    pub accepted_at: SystemTime,
    pub worker_id: String,
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub connector_release: ConnectorReleaseRef,
    pub correlation_id: AuditCorrelationId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuditAcceptanceState {
    Acknowledged,
}

/// Proof that the audit owner acknowledged the exact probe before dispatch.
#[derive(Clone, Debug, PartialEq)]
pub struct IdentityProbeAuditAcceptance {
    pub worker_id: String,
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub correlation_id: AuditCorrelationId,
    pub state: AuditAcceptanceState,
}

impl IdentityProbeAuditAcceptance {
    pub fn acknowledged(
        worker_id: String,
        attempt_ref: AuthorizationAttemptRef,
        staged_bundle_ref: SecretVersionRef,
        correlation_id: AuditCorrelationId,
    ) -> Self {
        Self {
            worker_id,
            attempt_ref,
            staged_bundle_ref,
            correlation_id,
            state: AuditAcceptanceState::Acknowledged,
        }
    }
}

/// Durable audit-acceptance owner. A transport-level publish acknowledgement
/// is not enough; implementations return only after the audit is accepted.
pub trait IdentityProbeAudit: Send + Sync + 'static {
    fn accept(
        &self,
        request: &IdentityProbeAuditRequest,
    ) -> impl Future<Output = Result<IdentityProbeAuditAcceptance, IdentityError>> + Send;
}

/// The sole staged-credential operation available to the executor.
///
/// Implementations must send exactly the supplied AttemptRef-only request.
/// They must not add a live SecretRef, force a refresh, or retry a timed-out
/// resolve.
pub trait StagedAccessResolver: Send + Sync + 'static {
    fn resolve(
        &self,
        request: ResolveForTrustedUseRequest,
    ) -> impl Future<Output = Result<SealedAccess, IdentityError>> + Send;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderIdentityResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub content_encoding: Option<String>,
    pub body: Vec<u8>,
}

/// One bounded provider call. The query is always from the reviewed catalog, and
/// the bearer token is passed only to this trusted provider-facing port.
pub trait IdentityProviderTransport: Send + Sync + 'static {
    /// Existing GraphQL-only transports reject GET until they implement it.
    fn get_identity(
        &self,
        _destination: &'static IdentityGet,
        _bearer: &[u8],
    ) -> impl Future<Output = Result<ProviderIdentityResponse, IdentityError>> + Send {
        std::future::ready(Err(IdentityError::Invalid(
            "identity GET is unsupported by this transport".into(),
        )))
    }

    fn post_graphql(
        &self,
        query: &'static IdentityQuery,
        bearer: &[u8],
    ) -> impl Future<Output = Result<ProviderIdentityResponse, IdentityError>> + Send;
}

/// Custody's sealed fingerprint operation.
pub trait IdentityCustody: Send + Sync + 'static {
    fn fingerprint(
        &self,
        request: FingerprintAccountIdentityRequest,
    ) -> impl Future<Output = Result<AccountIdentityReceipt, IdentityError>> + Send;
}

/// Connector-control's authoritative receipt read. This is separate from the
/// probe worker's fingerprint call because custody admits
/// `GetAccountIdentityReceipt` only from the registered connections service.
pub trait IdentityReceiptReader: Send + Sync + 'static {
    fn receipt(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<Option<AccountIdentityReceipt>, IdentityError>> + Send;
}

impl<T> IdentityReceiptReader for T
where
    T: AccountIdentity + Send + Sync + 'static,
{
    async fn receipt(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<Option<AccountIdentityReceipt>, IdentityError> {
        AccountIdentity::receipt(self, attempt_ref, staged_bundle_ref, correlation_id).await
    }
}
