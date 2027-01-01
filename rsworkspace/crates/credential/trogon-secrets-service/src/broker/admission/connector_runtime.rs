//! Connector control JetStream history adapter.
//!
//! Enabled by `connector-authority`. It reuses the Connector control crate's
//! existing readers and never writes.

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_connector_control::connection_grants::ConnectionGrantReader;
use trogon_connector_control::connection_permissions::ConnectionPermissionReader;
use trogon_connector_control::runtime::ConnectorRuntime;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionGrantRef, ConnectionRef, ConnectorReleaseRef, Digest, ProviderAppRef,
};
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1::ConnectorDefinition;
use trogonai_connections_proto::connections::v1alpha1::ConnectionConfiguration;
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleRef;

use super::facts::{
    AdmissionError, AppObservation, ConnectionGrantRecord, ConnectionObservation, ConnectionPermissionRecord,
    ReleaseObservation,
};
use super::ports::{ConnectionGrantStateSource, ConnectionHistory, ConnectionPermissionStateSource};
use crate::authorization_code_custody::{ConnectorExchangeHistory, ConnectorExchangeHistoryError};

impl ConnectionGrantStateSource for ConnectionGrantReader {
    async fn grant_state(&self, reference: &ConnectionGrantRef) -> Result<ConnectionGrantRecord, AdmissionError> {
        let read = self
            .load_ref(reference)
            .await
            .map_err(|_| AdmissionError::Unavailable)?;
        let grant = read.present().cloned().ok_or(AdmissionError::Denied("grant missing"))?;
        Ok(ConnectionGrantRecord {
            grant_ref: reference.clone(),
            grant,
            stream_revision: read.stream_revision,
        })
    }
}

impl ConnectionPermissionStateSource for ConnectionPermissionReader {
    async fn permission(&self, reference: &PolicyRuleRef) -> Result<ConnectionPermissionRecord, AdmissionError> {
        let read = self
            .load_ref(reference)
            .await
            .map_err(|_| AdmissionError::Unavailable)?;
        let permission = read
            .initialized()
            .cloned()
            .ok_or(AdmissionError::Denied("permit missing"))?;
        Ok(ConnectionPermissionRecord {
            policy_ref: read.policy_ref(),
            permission,
            stream_revision: read.stream_revision,
        })
    }
}

/// Reads Connection, release and ProviderApp state through the Connector
/// control runtime's existing JetStream history readers.
#[derive(Clone)]
pub struct ConnectorRuntimeHistory {
    runtime: ConnectorRuntime,
}

impl ConnectorRuntimeHistory {
    pub fn new(runtime: ConnectorRuntime) -> Self {
        Self { runtime }
    }
}

impl ConnectorExchangeHistory for ConnectorRuntimeHistory {
    async fn release(
        &self,
        reference: &ConnectorReleaseRef,
    ) -> Result<Option<(ConnectorRelease, u64)>, ConnectorExchangeHistoryError> {
        ConnectorExchangeHistory::release(&self.runtime, reference).await
    }

    async fn app(
        &self,
        reference: &ProviderAppRef,
    ) -> Result<Option<(ProviderApp, u64)>, ConnectorExchangeHistoryError> {
        ConnectorExchangeHistory::app(&self.runtime, reference).await
    }
}

impl crate::broker_material::RefreshAppSource for ConnectorRuntimeHistory {
    async fn app(
        &self,
        reference: &ProviderAppRef,
    ) -> Result<crate::broker_material::RefreshAppFacts, crate::broker_material::RefreshProfileError> {
        crate::broker_material::RefreshAppSource::app(&self.runtime, reference).await
    }
}

impl ConnectionHistory for ConnectorRuntimeHistory {
    async fn connection(&self, reference: &ConnectionRef) -> Result<ConnectionObservation, AdmissionError> {
        let parent = reference
            .resource_parent
            .as_option()
            .ok_or(AdmissionError::Denied("connection parent"))?;
        let id = reference
            .connection_id
            .as_option()
            .ok_or(AdmissionError::Denied("connection id"))?;
        let (state, revision) = self
            .runtime
            .load_connection(parent, &id.value)
            .await
            .map_err(|_| AdmissionError::Unavailable)?;
        let connection = state.present().ok_or(AdmissionError::Denied("connection missing"))?;
        if connection.id.as_option() != Some(id) || connection.resource_parent.as_option() != Some(parent) {
            return Err(AdmissionError::Denied("connection identity"));
        }
        let committed = connection
            .configuration
            .as_option()
            .ok_or(AdmissionError::Denied("connection configuration"))?;
        verify_configuration(committed, reference)?;
        let configuration = committed
            .configuration
            .as_option()
            .cloned()
            .ok_or(AdmissionError::Denied("connection configuration"))?;
        let authorization = connection
            .authorization
            .as_option()
            .cloned()
            .ok_or(AdmissionError::Denied("connection authorization"))?;
        let owner = connection
            .owner
            .as_option()
            .cloned()
            .ok_or(AdmissionError::Denied("connection owner"))?;
        let lifecycle = connection
            .lifecycle
            .as_known()
            .ok_or(AdmissionError::Denied("connection lifecycle"))?;
        let mcp_endpoint_origins = connection
            .mcp_protected_resource
            .as_option()
            .map(|resource| resource.endpoint_origins.clone())
            .unwrap_or_default();
        let acknowledged_egress_hosts = connection
            .acknowledged_egress_hosts
            .as_option()
            .map(|acknowledged| acknowledged.hosts.clone())
            .unwrap_or_default();
        Ok(ConnectionObservation {
            connection_ref: reference.clone(),
            configuration_digest: committed
                .configuration_digest
                .as_option()
                .cloned()
                .ok_or(AdmissionError::Denied("configuration digest"))?,
            configuration,
            authorization,
            owner,
            provider_app_ref: connection.provider_app_ref.as_option().cloned(),
            lifecycle,
            mcp_endpoint_origins,
            acknowledged_egress_hosts,
            stream_revision: revision.unwrap_or(0),
        })
    }

    async fn release(&self, reference: &ConnectorReleaseRef) -> Result<ReleaseObservation, AdmissionError> {
        let parent = reference
            .resource_parent
            .as_option()
            .ok_or(AdmissionError::Denied("release parent"))?;
        let id = reference
            .release_id
            .as_option()
            .ok_or(AdmissionError::Denied("release id"))?;
        let (state, revision) = self
            .runtime
            .load_release(parent, &id.value)
            .await
            .map_err(|_| AdmissionError::Unavailable)?;
        let release = state.present().ok_or(AdmissionError::Denied("release missing"))?;
        if release.release_id.as_option() != Some(id) || release.resource_parent.as_option() != Some(parent) {
            return Err(AdmissionError::Denied("release identity"));
        }
        if release.definition_digest.as_option() != reference.definition_digest.as_option() {
            return Err(AdmissionError::Denied("release digest"));
        }
        verify_definition(release)?;
        let standing = release
            .standing
            .as_known()
            .ok_or(AdmissionError::Denied("release standing"))?;
        Ok(ReleaseObservation {
            release_ref: reference.clone(),
            standing,
            definition: release
                .definition
                .as_option()
                .cloned()
                .ok_or(AdmissionError::Denied("release definition"))?,
            stream_revision: revision.unwrap_or(0),
        })
    }

    async fn app(&self, reference: &ProviderAppRef) -> Result<AppObservation, AdmissionError> {
        let parent = reference
            .resource_parent
            .as_option()
            .ok_or(AdmissionError::Denied("app parent"))?;
        let id = reference
            .provider_app_id
            .as_option()
            .ok_or(AdmissionError::Denied("app id"))?;
        let (state, revision) = self
            .runtime
            .load_app(parent, &id.value)
            .await
            .map_err(|_| AdmissionError::Unavailable)?;
        let app = state.present().ok_or(AdmissionError::Denied("app missing"))?;
        if app.provider_app_id.as_option() != Some(id) || app.resource_parent.as_option() != Some(parent) {
            return Err(AdmissionError::Denied("app identity"));
        }
        let lifecycle = app
            .lifecycle
            .as_known()
            .ok_or(AdmissionError::Denied("app lifecycle"))?;
        Ok(AppObservation {
            app_ref: reference.clone(),
            lifecycle,
            stream_revision: revision.unwrap_or(0),
        })
    }
}

fn verify_configuration(
    committed: &trogonai_connections_proto::connections::v1alpha1::CommittedConfiguration,
    reference: &ConnectionRef,
) -> Result<(), AdmissionError> {
    if committed.configuration_digest.as_option() != reference.configuration_digest.as_option() {
        return Err(AdmissionError::Denied("configuration digest"));
    }
    let digest = committed
        .configuration_digest
        .as_option()
        .ok_or(AdmissionError::Denied("configuration digest"))?;
    verify_digest(digest, &committed.configuration_bytes)?;
    let decoded = ConnectionConfiguration::decode_from_slice(&committed.configuration_bytes)
        .map_err(|_| AdmissionError::Denied("configuration bytes"))?;
    if committed.configuration.as_option() != Some(&decoded) {
        return Err(AdmissionError::Denied("configuration bytes"));
    }
    Ok(())
}

fn verify_definition(
    release: &trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease,
) -> Result<(), AdmissionError> {
    let digest = release
        .definition_digest
        .as_option()
        .ok_or(AdmissionError::Denied("release digest"))?;
    verify_digest(digest, &release.definition_bytes)?;
    let decoded = ConnectorDefinition::decode_from_slice(&release.definition_bytes)
        .map_err(|_| AdmissionError::Denied("release definition"))?;
    if release.definition.as_option() != Some(&decoded) {
        return Err(AdmissionError::Denied("release definition"));
    }
    Ok(())
}

fn verify_digest(digest: &Digest, bytes: &[u8]) -> Result<(), AdmissionError> {
    if digest.algorithm != "sha256" || digest.value.len() != 32 {
        return Err(AdmissionError::Denied("digest shape"));
    }
    if Sha256::digest(bytes).as_slice() != digest.value.as_slice() {
        return Err(AdmissionError::Denied("digest mismatch"));
    }
    Ok(())
}
