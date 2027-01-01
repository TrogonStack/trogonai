use std::future::Future;

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionId, ConnectionOwner, ConnectorReleaseRef, CredentialBinding, CredentialRoleName, ProjectResourceParent,
};
use trogonai_connections_proto::connections::v1alpha1::AuthorizationRecord;
use trogonai_credential_broker_proto::v1alpha1::StaticCredentialKind;

use super::{ReviewedStaticRelease, StaticConnectionPortError, StaticReservationKey, UnavailableStaticAuthority};

#[derive(Clone, Debug, PartialEq)]
pub struct ExistingStaticConnection {
    pub connection_id: ConnectionId,
    pub revision: u64,
    pub kind: StaticCredentialKind,
    pub role: CredentialRoleName,
    pub release: ReviewedStaticRelease,
    pub owner: ConnectionOwner,
    pub configuration: trogonai_connections_proto::connections::v1alpha1::CommittedConfiguration,
    pub authorization: AuthorizationRecord,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReserveStaticConnection {
    pub request_key: StaticReservationKey,
    pub connection_id: ConnectionId,
    pub parent: ProjectResourceParent,
    pub connector_release: ConnectorReleaseRef,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReservedStaticConnection {
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActivateStaticConnection {
    pub request_key: StaticReservationKey,
    pub connection_id: ConnectionId,
    pub parent: ProjectResourceParent,
    pub revision: u64,
    pub configuration: trogonai_connections_proto::connections::v1alpha1::CommittedConfiguration,
    pub authorization: AuthorizationRecord,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplaceStaticBindings {
    pub request_key: StaticReservationKey,
    pub connection_id: ConnectionId,
    pub parent: ProjectResourceParent,
    pub revision: u64,
    pub bindings: Vec<CredentialBinding>,
}

pub trait StaticConnectionReader: Send + Sync {
    fn load(
        &self,
        connection_id: &ConnectionId,
        parent: &ProjectResourceParent,
    ) -> impl Future<Output = Result<ExistingStaticConnection, StaticConnectionPortError>> + Send;
}

pub trait StaticConnectionReserver: Send + Sync {
    fn reserve(
        &self,
        request: ReserveStaticConnection,
    ) -> impl Future<Output = Result<ReservedStaticConnection, StaticConnectionPortError>> + Send;
}

pub trait StaticConnectionActivator: Send + Sync {
    fn activate(
        &self,
        request: ActivateStaticConnection,
    ) -> impl Future<Output = Result<(), StaticConnectionPortError>> + Send;
}

pub trait StaticCredentialBindingReplacer: Send + Sync {
    fn replace_bindings(
        &self,
        request: ReplaceStaticBindings,
    ) -> impl Future<Output = Result<(), StaticConnectionPortError>> + Send;
}

impl StaticConnectionReader for UnavailableStaticAuthority {
    async fn load(
        &self,
        _connection_id: &ConnectionId,
        _parent: &ProjectResourceParent,
    ) -> Result<ExistingStaticConnection, StaticConnectionPortError> {
        Err(StaticConnectionPortError::Unavailable)
    }
}

impl StaticConnectionReserver for UnavailableStaticAuthority {
    async fn reserve(
        &self,
        _request: ReserveStaticConnection,
    ) -> Result<ReservedStaticConnection, StaticConnectionPortError> {
        Err(StaticConnectionPortError::Unavailable)
    }
}

impl StaticConnectionActivator for UnavailableStaticAuthority {
    async fn activate(&self, _request: ActivateStaticConnection) -> Result<(), StaticConnectionPortError> {
        Err(StaticConnectionPortError::Unavailable)
    }
}

impl StaticCredentialBindingReplacer for UnavailableStaticAuthority {
    async fn replace_bindings(&self, _request: ReplaceStaticBindings) -> Result<(), StaticConnectionPortError> {
        Err(StaticConnectionPortError::Unavailable)
    }
}

#[cfg(feature = "connector-authority")]
mod connector_runtime;

#[cfg(feature = "connector-authority")]
pub use connector_runtime::ConnectorRuntimeStaticConnections;
