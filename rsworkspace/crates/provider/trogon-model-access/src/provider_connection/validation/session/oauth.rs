//! A personal Session uses Connections authority for every dispatch. The host
//! pins the approved application, release and HTTP destination independently
//! of the signed Session plan. The broker alone manages token versions.
mod grant;
mod relay;
mod workload;
pub use workload::{GatewayAccount, GatewaySelection, gateway_connection_sha256};

pub(super) use relay::OAuthReply;
#[cfg(test)]
pub(super) use relay::StreamTransport;
pub use relay::{OAuthRelay, RelayError};

pub use super::protocol::PersonalProtocol;
use super::{ManagedReadyPlanIdentity, ResolvedModelRoute, SessionRouteError, TenantAccount};
use async_trait::async_trait;
use buffa::Message;
use sha2::{Digest as _, Sha256};
use std::sync::Arc;
use trogon_connector_control::{connection_grants::ConnectionGrantReader, runtime::ConnectorRuntime};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::{
    connections::{
        state::v1alpha1::Connection,
        v1alpha1::{ConnectionConfiguration, ConnectionLifecycle, authentication},
    },
    grants::state::v1alpha1::ConnectionGrant,
};

/// Supplied by the trusted model deployment, never selected by the turn RPC.
#[derive(Clone)]
pub struct PersonalRoute {
    pub tenant: TenantAccount,
    pub connection: types::ConnectionRef,
    pub app: types::ProviderAppRef,
    pub binding: types::ProxyBinding,
    pub model: String,
    pub protocol: PersonalProtocol,
}

impl PersonalRoute {
    pub(super) fn streaming(&self) -> bool {
        self.binding.transport_profile.as_known() == Some(types::HttpTransportProfile::ModelSseHttpsV1)
    }

    /// Populate the connection and credential pins before admission. Rotation
    /// behind the same secret reference leaves these fields unchanged.
    pub fn bind(
        &self,
        reader: &SubjectPrincipal,
        current: &Connection,
        route: &mut ResolvedModelRoute,
    ) -> Result<(), SessionRouteError> {
        let pin = self.pin(reader, current)?;
        if route.protocol.and_then(|p| p.as_known()) != Some(self.protocol.protocol())
            || route.provider_subject.is_set()
            || route.provider_model.value != self.model
        {
            return Err(SessionRouteError::Route);
        }
        route.connection_id.get_or_insert_default().value = self.connection.connection_id.value.clone();
        let config = route.connection_configuration_digest.get_or_insert_default();
        config.algorithm = "sha256".into();
        config.value = self.connection.configuration_digest.value.clone();
        route.credential_binding_id.get_or_insert_default().value = self.binding.binding_id.value.clone();
        let credential = route.credential_configuration_digest.get_or_insert_default();
        credential.algorithm = "sha256".into();
        credential.value = pin.to_vec();
        Ok(())
    }

    fn pin(&self, reader: &SubjectPrincipal, current: &Connection) -> Result<[u8; 32], SessionRouteError> {
        if !self.protocol.valid_model(&self.model) {
            return Err(SessionRouteError::Route);
        }
        self.connection_pin(reader, current)
    }

    fn connection_pin(&self, reader: &SubjectPrincipal, current: &Connection) -> Result<[u8; 32], SessionRouteError> {
        let owner = matches!(
            &current.owner.owner,
            Some(types::connection_owner::Owner::Person(person))
                if person.principal_id.value == reader.principal_id().as_str()
        );
        let config = &current.configuration;
        let decoded = ConnectionConfiguration::decode_from_slice(&config.configuration_bytes)
            .map_err(|_| SessionRouteError::Route)?;
        if config.configuration.as_option() != Some(&decoded)
            || decoded.contract_version != "1"
            || decoded.connector_release_ref != current.connector_release_ref
            || decoded.provider_app_ref != current.provider_app_ref
            || decoded.actor_subject_kind.as_known() != Some(types::ProviderSubjectKind::User)
            || !matches!(
                decoded.authentication.method,
                Some(authentication::Method::OauthAuthorizationGrant(_))
            )
        {
            return Err(SessionRouteError::Route);
        }
        match self.app.resource_parent.scope.as_ref() {
            Some(types::provider_app_parent::Scope::Platform(_)) => {}
            Some(types::provider_app_parent::Scope::Project(parent))
                if Some(parent.as_ref()) == current.resource_parent.as_option() => {}
            _ => return Err(SessionRouteError::Route),
        }
        let reference = &self.connection;
        let release = &reference.connector_release_ref;
        let binding = &self.binding;
        if reader.kind() != PrincipalKind::Person
            || !owner
            || current.lifecycle.as_known() != Some(ConnectionLifecycle::Active)
            || current.revocation.is_set()
            || !current.suspension_reasons.is_empty()
            || current.id != reference.connection_id
            || current.id.value.is_empty()
            || current.resource_parent != reference.resource_parent
            || reference.resource_parent.project_id.value.is_empty()
            || current.connector_release_ref != *release
            || release.release_id.value.is_empty()
            || release.resource_parent.connector_id.value.is_empty()
            || release.definition_digest.algorithm != "sha256"
            || release.definition_digest.value.len() != 32
            || current.provider_app_ref.as_option() != Some(&self.app)
            || self.app.provider_app_id.value.is_empty()
            || config.configuration_digest != reference.configuration_digest
            || config.configuration_digest.algorithm != "sha256"
            || config.configuration_bytes.is_empty()
            || config.configuration_digest.value.as_slice() != &Sha256::digest(&config.configuration_bytes)[..]
            || binding.binding_id.value.is_empty()
            || binding.credential_role.value.is_empty()
            || binding.upstream.host.is_empty()
            || binding.upstream.port != 443
            || binding.api_destination_id.value.is_empty()
            || !matches!(
                binding.transport_profile.as_known(),
                Some(types::HttpTransportProfile::FiniteBufferedHttpsV1 | types::HttpTransportProfile::ModelSseHttpsV1)
            )
        {
            return Err(SessionRouteError::Route);
        }
        let auth = &current.authorization;
        let account = &auth.provider_account;
        let [credential] = auth.bindings.as_slice() else {
            return Err(SessionRouteError::Credential);
        };
        if auth.authorization_generation == 0
            || auth.attempt_id.value.is_empty()
            || auth.provisioning.is_set()
            || account.subject_kind.as_known() != Some(types::ProviderSubjectKind::User)
            || account.fingerprint.value.len() != 32
            || account.fingerprint.generation == 0
            || auth.account_claim_id.value.is_empty()
            || credential.role != binding.credential_role
            || credential.secret_ref.id.is_empty()
            || credential.binding_generation == 0
            || credential.borrowed
        {
            return Err(SessionRouteError::Credential);
        }
        let mut hash = Sha256::new();
        // Retain the existing Responses pin for already admitted Sessions.
        match self.protocol {
            PersonalProtocol::Responses => hash.update(b"trogonai.model-access.personal-oauth.v1\0"),
            PersonalProtocol::Messages => hash.update(b"trogonai.model-access.personal-oauth.messages.v1\0"),
        }
        for field in [
            self.tenant.to_string().into_bytes(),
            reader.to_string().into_bytes(),
            reference.encode_to_vec(),
            self.app.encode_to_vec(),
            binding.encode_to_vec(),
            self.model.as_bytes().to_vec(),
            account.fingerprint.encode_to_vec(),
            auth.authorization_generation.to_be_bytes().to_vec(),
            credential.encode_to_vec(),
        ] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field);
        }
        Ok(hash.finalize().into())
    }
}

#[async_trait]
pub(super) trait Authority: Send + Sync {
    async fn connection(&self, reference: &types::ConnectionRef) -> Result<(Connection, u64), SessionRouteError>;
    async fn grant(&self, reference: &types::ConnectionGrantRef) -> Result<ConnectionGrant, SessionRouteError>;
}

struct Stores {
    connections: Arc<ConnectorRuntime>,
    grants: ConnectionGrantReader,
}

#[async_trait]
impl Authority for Stores {
    async fn connection(&self, reference: &types::ConnectionRef) -> Result<(Connection, u64), SessionRouteError> {
        let (state, revision) = self
            .connections
            .load_connection(&reference.resource_parent, &reference.connection_id.value)
            .await
            .map_err(|_| SessionRouteError::Unavailable)?;
        state.present().cloned().zip(revision).ok_or(SessionRouteError::Route)
    }
    async fn grant(&self, reference: &types::ConnectionGrantRef) -> Result<ConnectionGrant, SessionRouteError> {
        self.grants
            .load_ref(reference)
            .await
            .map_err(|_| SessionRouteError::Unavailable)?
            .present()
            .cloned()
            .ok_or(SessionRouteError::Credential)
    }
}

#[derive(Clone)]
pub struct PersonalOAuth {
    pub(super) relay: OAuthRelay,
    pub(super) route: PersonalRoute,
    pub(super) stores: Arc<dyn Authority>,
}

impl PersonalOAuth {
    pub fn new(
        route: PersonalRoute,
        relay: OAuthRelay,
        connections: Arc<ConnectorRuntime>,
        grants: ConnectionGrantReader,
    ) -> Self {
        Self {
            route,
            relay,
            stores: Arc::new(Stores { connections, grants }),
        }
    }

    pub(super) fn confirms(&self, key: &str) -> bool {
        self.relay.key_id() == key
    }

    pub(super) async fn verify(
        &self,
        tenant: &TenantAccount,
        reader: &SubjectPrincipal,
        identity: &ManagedReadyPlanIdentity,
        attempt: &str,
    ) -> Result<([u8; 32], u64), SessionRouteError> {
        let reference = &self.route.connection;
        if &self.route.tenant != tenant || reference.resource_parent.project_id.value != identity.project_id().value {
            return Err(SessionRouteError::Route);
        }
        let (current, revision) = self.stores.connection(reference).await?;
        let route = &identity.primary().route;
        let mut expected = route.as_option().ok_or(SessionRouteError::Route)?.clone();
        self.route.bind(reader, &current, &mut expected)?;
        if revision == 0 || route.as_option() != Some(&expected) {
            return Err(SessionRouteError::Route);
        }
        let grant = self.stores.grant(self.relay.grant_ref()).await?;
        grant::verify(
            &grant,
            &self.relay,
            &self.route.binding,
            identity,
            attempt,
            current.authorization.authorization_generation,
            reference,
        )?;
        if self.stores.connection(reference).await? != (current, revision) {
            return Err(SessionRouteError::Route);
        }
        let pin = expected
            .credential_configuration_digest
            .value
            .as_slice()
            .try_into()
            .map_err(|_| SessionRouteError::Credential)?;
        Ok((pin, revision))
    }
}
