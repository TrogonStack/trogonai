use std::future::Future;

use nkeys::XKey;
use trogon_credential_domain::RuntimeServiceId;
use trogon_std::SecretString;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{PrincipalId, ProjectResourceParent};
use zeroize::Zeroizing;

use super::{StaticAction, StaticManagementCaller, StaticMaterial};
use crate::{RequesterXkey, TenantAccount, XkeySealerError};

/// The exact tenant, operator, project, action and material admitted to the
/// custody workflow. Its fields come from the verified route, the tenant
/// directory and the opened management-edge submission.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedStaticRequest {
    pub tenant_id: NodeId,
    pub operator_id: PrincipalId,
    pub project: ProjectResourceParent,
    pub action: StaticAction,
    pub material: StaticMaterial,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredStaticManagementEdge {
    service: RuntimeServiceId,
    sender_xkey: RequesterXkey,
}

impl RegisteredStaticManagementEdge {
    pub fn new(service: RuntimeServiceId, sender_xkey: RequesterXkey) -> Self {
        Self { service, sender_xkey }
    }

    pub fn service(&self) -> &RuntimeServiceId {
        &self.service
    }

    pub fn sender_xkey(&self) -> &RequesterXkey {
        &self.sender_xkey
    }
}

/// Resolves the registered management edge for a route-authenticated caller.
///
/// A missing registration is a denial, never an empty or permissive edge.
pub trait StaticManagementEdgeRegistry: Send + Sync {
    fn registered_edge(
        &self,
        caller: &StaticManagementCaller,
    ) -> impl Future<Output = Result<RegisteredStaticManagementEdge, StaticControlError>> + Send;
}

/// Authorizes the operator and project asserted by the sealed submission.
pub trait StaticManagementOperatorAdmission: Send + Sync {
    fn admit(
        &self,
        edge: &RegisteredStaticManagementEdge,
        tenant_id: &NodeId,
        operator_id: &PrincipalId,
        project: &ProjectResourceParent,
    ) -> impl Future<Output = Result<(), StaticControlError>> + Send;
}

/// Resolves the tenant account in the protected route to its hierarchy node.
pub trait StaticTenantDirectory: Send + Sync {
    fn tenant_node(&self, tenant: &TenantAccount) -> impl Future<Output = Result<NodeId, StaticControlError>> + Send;
}

/// Adapts the broker's existing route-tenant directory to static control.
pub struct TenantDirectoryAdapter<T>(pub T);

impl<T> StaticTenantDirectory for TenantDirectoryAdapter<T>
where
    T: crate::broker::ports::TenantDirectory,
{
    async fn tenant_node(&self, tenant: &TenantAccount) -> Result<NodeId, StaticControlError> {
        self.0
            .tenant_node(tenant)
            .await
            .map_err(|_| StaticControlError::Unavailable)
    }
}

/// Opens the management-edge sealed submission with the registered sender
/// xkey. The implementation must not authenticate a key supplied by the
/// request.
pub trait StaticSubmissionOpener: Send + Sync {
    fn open(
        &self,
        sealed: &[u8],
        sender: &RequesterXkey,
    ) -> impl Future<Output = Result<Zeroizing<Vec<u8>>, StaticControlError>> + Send;
}

/// Production xkey opener. The sender is passed only after registry
/// admission has returned the registered management-edge key.
#[derive(Clone)]
pub struct XkeyStaticSubmissionOpener {
    service: XKey,
}

impl XkeyStaticSubmissionOpener {
    pub fn from_seed(seed: &SecretString) -> Result<Self, XkeySealerError> {
        let service = XKey::from_seed(seed.as_str()).map_err(|_| XkeySealerError::NotACurveSeed)?;
        Ok(Self { service })
    }
}

impl std::fmt::Debug for XkeyStaticSubmissionOpener {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("XkeyStaticSubmissionOpener")
            .field(&self.service.public_key())
            .finish()
    }
}

impl StaticSubmissionOpener for XkeyStaticSubmissionOpener {
    async fn open(&self, sealed: &[u8], sender: &RequesterXkey) -> Result<Zeroizing<Vec<u8>>, StaticControlError> {
        let opened = self
            .service
            .open(sealed, sender.key())
            .map_err(|_| StaticControlError::Denied)?;
        if opened.is_empty() {
            return Err(StaticControlError::Denied);
        }
        Ok(Zeroizing::new(opened))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticControlError {
    #[error("the static credential request is malformed")]
    Malformed,
    #[error("the static credential request is denied")]
    Denied,
    #[error("the static credential request conflicts with the accepted request")]
    Conflict,
    #[error("the static credential service is unavailable")]
    Unavailable,
    #[error("the Basic credential durable storage layout is not pinned")]
    BasicStorageNotPinned,
    #[error("the static credential service could not complete the operation")]
    Internal,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticCandidateMaterialError {
    #[error("the candidate already exists with different material")]
    Conflict,
    #[error("the candidate material store is unavailable")]
    Unavailable,
    #[error("the candidate material write outcome is unknown")]
    OutcomeUnknown,
    #[error("the candidate material failed its integrity checks")]
    Integrity,
    #[error("the Basic credential durable storage layout is not pinned")]
    BasicStorageNotPinned,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticConnectionPortError {
    #[error("the Connection authority denied the operation")]
    Denied,
    #[error("the Connection authority is unavailable")]
    Unavailable,
    #[error("the Connection revision changed")]
    RevisionConflict,
    #[error("the Connection authority found different committed intent")]
    Conflict,
    #[error("the Connection authority returned malformed facts")]
    Integrity,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticReleasePortError {
    #[error("the Connector release is unavailable")]
    Unavailable,
    #[error("the Connector release is not published or does not match the reference")]
    Denied,
}

/// Fail-closed implementation used when a production authority has not been
/// supplied yet.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableStaticAuthority;

impl StaticManagementEdgeRegistry for UnavailableStaticAuthority {
    async fn registered_edge(
        &self,
        _caller: &StaticManagementCaller,
    ) -> Result<RegisteredStaticManagementEdge, StaticControlError> {
        Err(StaticControlError::Unavailable)
    }
}

impl StaticManagementOperatorAdmission for UnavailableStaticAuthority {
    async fn admit(
        &self,
        _edge: &RegisteredStaticManagementEdge,
        _tenant_id: &NodeId,
        _operator_id: &PrincipalId,
        _project: &ProjectResourceParent,
    ) -> Result<(), StaticControlError> {
        Err(StaticControlError::Unavailable)
    }
}

impl StaticTenantDirectory for UnavailableStaticAuthority {
    async fn tenant_node(&self, _tenant: &TenantAccount) -> Result<NodeId, StaticControlError> {
        Err(StaticControlError::Unavailable)
    }
}

impl StaticSubmissionOpener for UnavailableStaticAuthority {
    async fn open(&self, _sealed: &[u8], _sender: &RequesterXkey) -> Result<Zeroizing<Vec<u8>>, StaticControlError> {
        Err(StaticControlError::Unavailable)
    }
}
