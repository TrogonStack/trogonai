//! Managed relay admission rereads the current connector release, workload
//! permission, app registration and account claim for every request.
use std::sync::Arc;
use trogon_connector_control::{
    connection_permissions::{ConnectionPermissionRead, ConnectionPermissionReader, ConnectionPermissionState},
    runtime::ConnectorRuntime,
};
use trogon_connector_relay::{
    ConnectionPermitSource, LiveConnection, LiveConnectionSource, execution::IngressAdmissionError,
    execution::ingress_admission::LiveHttpAuthentication,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionOwner, ConnectionRef, ConnectionUseMode,
};
use trogonai_connections_proto::{
    catalog::v1alpha1::ConnectorReleaseStanding, grants::v1alpha1::ConnectionGrantTerms,
    provider_apps::v1alpha1::ProviderAppLifecycle,
};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleRef;
use trogonai_policy_proto::connection_permissions::{
    state::v1alpha1 as permission,
    v1alpha1::{
        ConnectionCeiling, ConnectionPermissionParent, ConnectionPermissionPolicy, ConnectionPermit, ConnectionTarget,
        WorkloadPurpose, connection_target,
    },
};

#[derive(Clone)]
pub(super) enum Permit {
    Protected(Arc<ConnectionPermissionReader>),
    IsolatedTest(Arc<ConnectionGrantTerms>),
}

impl ConnectionPermitSource for Permit {
    async fn load(&self, reference: &PolicyRuleRef) -> Result<ConnectionPermissionRead, IngressAdmissionError> {
        let terms = match self {
            Self::Protected(reader) => return ConnectionPermitSource::load(reader.as_ref(), reference).await,
            Self::IsolatedTest(terms) => terms,
        };
        if Some(reference) != terms.admitting_permit_ref.as_option() {
            return Err(IngressAdmissionError::NotPermitted);
        }
        let connection = &terms.connection_ref;
        let permit = ConnectionPermit {
            target: ConnectionTarget {
                target: Some(connection_target::Target::ConnectionId(Box::new(
                    connection.connection_id.as_option().unwrap().clone(),
                ))),
            }
            .into(),
            modes: vec![ConnectionUseMode::HttpProxy.into()],
            workload_purposes: vec![WorkloadPurpose::ModelInference.into()],
            ceiling: ConnectionCeiling {
                connector_id: connection.connector_release_ref.resource_parent.connector_id.clone(),
                http_requests: terms.authority_ceiling.http_requests.clone(),
                ..Default::default()
            }
            .into(),
        };
        let initialized = permission::InitializedConnectionPermission {
            subject: reference.subject.clone(),
            policy: ConnectionPermissionPolicy {
                permitted: vec![permit],
            }
            .into(),
            provisioning_id: Some("fixture".into()),
            resource_parent: ConnectionPermissionParent {
                subject: reference.subject.clone(),
            }
            .into(),
        };
        Ok(ConnectionPermissionRead {
            subject: reference.subject.as_option().unwrap().clone(),
            state: ConnectionPermissionState(permission::State {
                state: Some(permission::state::State::Initialized(Box::new(initialized))),
            }),
            stream_revision: 1,
        })
    }
}

#[derive(Clone)]
pub(super) struct Connections {
    pub(super) runtime: Arc<ConnectorRuntime>,
    pub(super) owner: ConnectionOwner,
    pub(super) access: Option<Arc<super::issuance::Access>>,
}

impl LiveConnectionSource for Connections {
    async fn load(&self, reference: &ConnectionRef) -> Result<Option<LiveConnection>, IngressAdmissionError> {
        let (state, revision) = self
            .runtime
            .load_connection(&reference.resource_parent, &reference.connection_id.value)
            .await
            .map_err(|_| IngressAdmissionError::Internal)?;
        let Some(current) = state.present() else {
            return Ok(None);
        };
        let auth = current
            .authorization
            .as_option()
            .ok_or(IngressAdmissionError::ConnectionUnavailable)?;
        if current.owner.as_option() != Some(&self.owner)
            || current.resource_parent != reference.resource_parent
            || current.id != reference.connection_id
            || current.connector_release_ref != reference.connector_release_ref
            || current.configuration.configuration_digest != reference.configuration_digest
            || current.provider_app_ref.provider_app_id.value
                != self.access.as_ref().map_or("app", |a| a.identity.app_id())
            || current.configuration.configuration.provider_app_ref != current.provider_app_ref
        {
            return Err(IngressAdmissionError::ConnectionUnavailable);
        }
        let release_standing = if let Some(access) = &self.access {
            access
                .identity
                .verify(&access.person)
                .await
                .map_err(|_| IngressAdmissionError::NotPermitted)?;
            if let Some(claim) = &access.claim {
                claim.verify().await.map_err(|_| IngressAdmissionError::NotPermitted)?;
            }
            let release = &current.connector_release_ref;
            let (state, _) = self
                .runtime
                .load_release(&release.resource_parent, &release.release_id.value)
                .await
                .map_err(|_| IngressAdmissionError::Internal)?;
            state
                .present()
                .filter(|record| record.definition_digest == release.definition_digest)
                .and_then(|record| record.standing.as_known())
                .ok_or(IngressAdmissionError::ConnectionUnavailable)?
        } else {
            ConnectorReleaseStanding::Published
        };
        Ok(Some(LiveConnection {
            connection_ref: reference.clone(),
            configuration_digest: current.configuration.configuration_digest.as_option().unwrap().clone(),
            lifecycle: current.lifecycle.as_known().ok_or(IngressAdmissionError::Internal)?,
            authorization_generation: auth.authorization_generation,
            authentication: LiveHttpAuthentication::Credentialed(
                auth.bindings
                    .iter()
                    .filter_map(|binding| binding.role.as_option().cloned())
                    .collect(),
            ),
            granted_scopes: auth.granted_authority.scopes.clone(),
            owner: self.owner.clone(),
            release_ref: current.connector_release_ref.as_option().unwrap().clone(),
            release_standing,
            app_lifecycle: Some(ProviderAppLifecycle::Active),
            stream_revision: revision.unwrap_or_default(),
        }))
    }
}
