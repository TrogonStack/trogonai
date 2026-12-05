use std::future::Future;

use trogonai_proto::connections::connections::v1alpha1::AuthorizationRecord;
use trogonai_proto::connections::types::v1alpha1::{
    ConnectionId, ConnectionOwner, ConnectorReleaseRef, CredentialBinding, CredentialRoleName, ProjectResourceParent,
};
use trogonai_proto::secrets::broker::v1alpha1::StaticCredentialKind;

use super::{ReviewedStaticRelease, StaticConnectionPortError, StaticReservationKey, UnavailableStaticAuthority};

#[derive(Clone, Debug, PartialEq)]
pub struct ExistingStaticConnection {
    pub connection_id: ConnectionId,
    pub revision: u64,
    pub kind: StaticCredentialKind,
    pub role: CredentialRoleName,
    pub release: ReviewedStaticRelease,
    pub owner: ConnectionOwner,
    pub configuration: trogonai_proto::connections::connections::v1alpha1::CommittedConfiguration,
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
    pub configuration: trogonai_proto::connections::connections::v1alpha1::CommittedConfiguration,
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
mod connector_runtime {
    use std::str::FromStr;

    use buffa::{Message as _, MessageField};
    use sha2::{Digest as _, Sha256};
    use trogon_connector_control::connections::{ReserveConnection, UpdateConnection};
    use trogon_connector_control::runtime::{ConnectorRuntime, RuntimeError};
    use trogon_decider_runtime::CommandId;
    use trogonai_proto::connections::catalog::v1alpha1::{ConnectorDefinition, ConnectorReleaseStanding};
    use trogonai_proto::connections::connections::v1alpha1::{
        ActivateConnection, CommittedConfiguration, ConnectionConfiguration, ConnectionLifecycle,
        ReplaceCredentialBindings, authentication,
    };
    use trogonai_proto::connections::types::v1alpha1::{
        ConnectionId, ConnectionOwner, ConnectorReleaseRef, ProjectResourceParent, connection_owner,
    };
    use trogonai_proto::secrets::broker::v1alpha1::StaticCredentialKind;

    use super::*;
    use crate::static_credential_control::{StaticReleaseReader, resolve_static_profile};

    const RESERVE_NAMESPACE: &str = "8f6f2f64-a6e4-4d7f-9f0a-2b6a3a7f0001";
    const ACTIVATE_NAMESPACE: &str = "8f6f2f64-a6e4-4d7f-9f0a-2b6a3a7f0002";
    const REPLACE_NAMESPACE: &str = "8f6f2f64-a6e4-4d7f-9f0a-2b6a3a7f0003";

    /// Real Connector control adapter. It only reads and submits commands;
    /// it has no fixture authority and cannot bypass control's decider.
    #[derive(Clone)]
    pub struct ConnectorRuntimeStaticConnections {
        runtime: ConnectorRuntime,
    }

    impl ConnectorRuntimeStaticConnections {
        pub fn new(runtime: ConnectorRuntime) -> Self {
            Self { runtime }
        }

        async fn load_release_exact(
            &self,
            reference: &ConnectorReleaseRef,
        ) -> Result<ReviewedStaticRelease, StaticConnectionPortError> {
            let parent = reference
                .resource_parent
                .as_option()
                .ok_or(StaticConnectionPortError::Integrity)?;
            let id = reference
                .release_id
                .as_option()
                .ok_or(StaticConnectionPortError::Integrity)?;
            let (state, _) = self
                .runtime
                .load_release(parent, &id.value)
                .await
                .map_err(|_| StaticConnectionPortError::Unavailable)?;
            let release = state.present().ok_or(StaticConnectionPortError::Denied)?;
            if release.release_id.as_option() != Some(id)
                || release.resource_parent.as_option() != Some(parent)
                || release.definition_digest.as_option() != reference.definition_digest.as_option()
            {
                return Err(StaticConnectionPortError::Denied);
            }
            let digest = release
                .definition_digest
                .as_option()
                .ok_or(StaticConnectionPortError::Integrity)?;
            verify_digest(digest, &release.definition_bytes)?;
            let definition = ConnectorDefinition::decode_from_slice(&release.definition_bytes)
                .map_err(|_| StaticConnectionPortError::Integrity)?;
            if release.definition.as_option() != Some(&definition) {
                return Err(StaticConnectionPortError::Integrity);
            }
            let standing = release
                .standing
                .as_known()
                .ok_or(StaticConnectionPortError::Integrity)?;
            if standing != ConnectorReleaseStanding::Published {
                return Err(StaticConnectionPortError::Denied);
            }
            Ok(ReviewedStaticRelease {
                reference: reference.clone(),
                standing,
                definition,
            })
        }
    }

    impl StaticReleaseReader for ConnectorRuntimeStaticConnections {
        async fn release(
            &self,
            reference: &ConnectorReleaseRef,
        ) -> Result<ReviewedStaticRelease, super::super::StaticReleasePortError> {
            self.load_release_exact(reference).await.map_err(|error| match error {
                StaticConnectionPortError::Denied => super::super::StaticReleasePortError::Denied,
                _ => super::super::StaticReleasePortError::Unavailable,
            })
        }
    }

    impl StaticConnectionReader for ConnectorRuntimeStaticConnections {
        async fn load(
            &self,
            connection_id: &ConnectionId,
            parent: &ProjectResourceParent,
        ) -> Result<ExistingStaticConnection, StaticConnectionPortError> {
            let (state, revision) = self
                .runtime
                .load_connection(parent, &connection_id.value)
                .await
                .map_err(|_| StaticConnectionPortError::Unavailable)?;
            let connection = state.present().ok_or(StaticConnectionPortError::Denied)?;
            if connection.id.as_option() != Some(connection_id)
                || connection.resource_parent.as_option() != Some(parent)
            {
                return Err(StaticConnectionPortError::Denied);
            }
            let lifecycle = connection
                .lifecycle
                .as_known()
                .ok_or(StaticConnectionPortError::Integrity)?;
            if !matches!(lifecycle, ConnectionLifecycle::Active | ConnectionLifecycle::Degraded) {
                return Err(StaticConnectionPortError::Denied);
            }
            let committed = connection
                .configuration
                .as_option()
                .cloned()
                .ok_or(StaticConnectionPortError::Integrity)?;
            verify_committed_configuration(&committed)?;
            let configuration = committed
                .configuration
                .as_option()
                .ok_or(StaticConnectionPortError::Integrity)?;
            let kind = match configuration
                .authentication
                .as_option()
                .and_then(|authentication| authentication.method.as_ref())
            {
                Some(authentication::Method::ApiCredential(_)) => StaticCredentialKind::ApiKey,
                Some(authentication::Method::Basic(_)) => StaticCredentialKind::Basic,
                _ => return Err(StaticConnectionPortError::Denied),
            };
            let release_ref = configuration
                .connector_release_ref
                .as_option()
                .cloned()
                .ok_or(StaticConnectionPortError::Integrity)?;
            let release = self.load_release_exact(&release_ref).await?;
            let profile = resolve_static_profile(kind, &release).map_err(|_| StaticConnectionPortError::Denied)?;
            let owner = connection
                .owner
                .as_option()
                .cloned()
                .ok_or(StaticConnectionPortError::Integrity)?;
            let authorization = connection
                .authorization
                .as_option()
                .cloned()
                .ok_or(StaticConnectionPortError::Integrity)?;
            Ok(ExistingStaticConnection {
                connection_id: connection_id.clone(),
                revision: revision.ok_or(StaticConnectionPortError::Integrity)?,
                kind,
                role: profile.role,
                release,
                owner,
                configuration: committed,
                authorization,
            })
        }
    }

    impl StaticConnectionReserver for ConnectorRuntimeStaticConnections {
        async fn reserve(
            &self,
            request: ReserveStaticConnection,
        ) -> Result<ReservedStaticConnection, StaticConnectionPortError> {
            let project_id = request
                .parent
                .project_id
                .as_option()
                .cloned()
                .ok_or(StaticConnectionPortError::Integrity)?;
            let owner = ConnectionOwner {
                owner: Some(connection_owner::Owner::Project(Box::new(
                    trogonai_proto::connections::types::v1alpha1::ProjectOwner {
                        project_id: project_id.into(),
                    },
                ))),
            };
            let command = ReserveConnection(trogonai_proto::connections::connections::v1alpha1::ReserveConnection {
                connection_id: MessageField::some(request.connection_id),
                owner: MessageField::some(owner),
                connector_release_ref: MessageField::some(request.connector_release),
                provider_app_ref: MessageField::none(),
                resource_parent: MessageField::some(request.parent),
            });
            let command_id = command_id(&request.request_key, RESERVE_NAMESPACE)?;
            let revision = self
                .runtime
                .reserve_connection_with_command_id(&command, command_id)
                .await
                .map_err(map_runtime)?;
            Ok(ReservedStaticConnection { revision })
        }
    }

    impl StaticConnectionActivator for ConnectorRuntimeStaticConnections {
        async fn activate(&self, request: ActivateStaticConnection) -> Result<(), StaticConnectionPortError> {
            let command = ActivateConnection {
                connection_id: MessageField::some(request.connection_id),
                configuration: MessageField::some(request.configuration),
                authorization: MessageField::some(request.authorization),
                mcp_protected_resource: MessageField::none(),
                egress_acknowledgement: MessageField::none(),
                resource_parent: MessageField::some(request.parent),
            };
            let command_id = command_id(&request.request_key, ACTIVATE_NAMESPACE)?;
            self.runtime
                .update_connection_with_command_id(&UpdateConnection::Activate(command), request.revision, command_id)
                .await
                .map_err(map_runtime)?;
            Ok(())
        }
    }

    impl StaticCredentialBindingReplacer for ConnectorRuntimeStaticConnections {
        async fn replace_bindings(&self, request: ReplaceStaticBindings) -> Result<(), StaticConnectionPortError> {
            let command = ReplaceCredentialBindings {
                connection_id: MessageField::some(request.connection_id),
                bindings: request.bindings,
                resource_parent: MessageField::some(request.parent),
            };
            let command_id = command_id(&request.request_key, REPLACE_NAMESPACE)?;
            self.runtime
                .update_connection_with_command_id(
                    &UpdateConnection::ReplaceBindings(command),
                    request.revision,
                    command_id,
                )
                .await
                .map_err(map_runtime)?;
            Ok(())
        }
    }

    fn command_id(key: &StaticReservationKey, namespace: &str) -> Result<CommandId, StaticConnectionPortError> {
        let namespace = CommandId::from_str(namespace)
            .map_err(|_| StaticConnectionPortError::Integrity)?
            .as_uuid();
        Ok(CommandId::derive(&namespace, key.storage_key().as_bytes()))
    }

    fn map_runtime(error: RuntimeError) -> StaticConnectionPortError {
        match error {
            RuntimeError::CommandConflict => StaticConnectionPortError::Conflict,
            RuntimeError::Revision(_) => StaticConnectionPortError::RevisionConflict,
            _ => StaticConnectionPortError::Unavailable,
        }
    }

    fn verify_committed_configuration(committed: &CommittedConfiguration) -> Result<(), StaticConnectionPortError> {
        let digest = committed
            .configuration_digest
            .as_option()
            .ok_or(StaticConnectionPortError::Integrity)?;
        verify_digest(digest, &committed.configuration_bytes)?;
        let decoded = ConnectionConfiguration::decode_from_slice(&committed.configuration_bytes)
            .map_err(|_| StaticConnectionPortError::Integrity)?;
        if committed.configuration.as_option() != Some(&decoded) {
            return Err(StaticConnectionPortError::Integrity);
        }
        Ok(())
    }

    fn verify_digest(
        digest: &trogonai_proto::connections::types::v1alpha1::Digest,
        bytes: &[u8],
    ) -> Result<(), StaticConnectionPortError> {
        if digest.algorithm != "sha256" || digest.value.len() != 32 {
            return Err(StaticConnectionPortError::Integrity);
        }
        if Sha256::digest(bytes).as_slice() != digest.value.as_slice() {
            return Err(StaticConnectionPortError::Integrity);
        }
        Ok(())
    }
}

#[cfg(feature = "connector-authority")]
pub use connector_runtime::ConnectorRuntimeStaticConnections;
