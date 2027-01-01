//! Bind the approved route to the exact connector release and custody record.
//! Resume only reads these histories. It cannot create a missing delegation.
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_connector_control::{
    catalog::PublishRelease,
    connections::{ReserveConnection, UpdateConnection},
    runtime::ConnectorRuntime,
};
use trogon_connector_relay::RelayConfirmationKey;
use trogon_identity_types::SubjectPrincipal;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::{
    catalog::v1alpha1 as catalog,
    connections::{state::v1alpha1::Connection, v1alpha1 as connection},
    grants::{state::v1alpha1::ConnectionGrant, v1alpha1 as grants},
};
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;

use super::{Endpoint, GatewayIdentity, NativeBrokerFixture, claim_tests::Claim, durable_secret_ref};

pub(super) struct Route<'a> {
    pub person: &'a SubjectPrincipal,
    pub id: &'a str,
    pub granted_authority: types::GrantedAuthority,
    pub endpoint: Endpoint,
    pub durable: bool,
    pub origin: &'a str,
    pub signer: &'a RelayConfirmationKey,
    pub identity: Arc<dyn GatewayIdentity>,
}

fn digest(bytes: &[u8]) -> types::Digest {
    types::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(bytes).to_vec(),
    }
}

fn rule(endpoint: Endpoint) -> types::HttpRequestRule {
    let (_, host, method, path) = endpoint.route();
    let mut rule = types::HttpRequestRule {
        path_prefix: path.into(),
        methods: vec![method.into()],
        ..Default::default()
    };
    let upstream = rule.host.get_or_insert_default();
    upstream.host = host.into();
    upstream.port = 443;
    rule
}

fn release(
    connector: &str,
    binding: &types::ProxyBinding,
    endpoint: Endpoint,
) -> Result<catalog::PublishConnectorRelease, ()> {
    let role = binding.credential_role.as_option().cloned().ok_or(())?;
    let rules = match endpoint {
        Endpoint::Key => vec![rule(Endpoint::Key)],
        Endpoint::Models | Endpoint::Responses => vec![rule(Endpoint::Models), rule(Endpoint::Responses)],
    };
    let method = catalog::AuthenticationMethod::OauthAuthorizationCode;
    let definition = catalog::ConnectorDefinition {
        authentication_methods: vec![method.into()],
        credential_roles: vec![catalog::CredentialRoleDefinition {
            role: binding.credential_role.clone(),
            kind: catalog::CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: method.into(),
        }],
        egress_hosts: vec![binding.upstream.as_option().cloned().ok_or(())?],
        proxy: catalog::ProxyProfile {
            transport_profile: binding.transport_profile,
            credential_injections: vec![catalog::CredentialInjection {
                role: binding.credential_role.clone(),
                placement: Some(catalog::credential_injection::Placement::Bearer(Box::default())),
            }],
            api_destinations: vec![catalog::ApiDestination {
                id: binding.api_destination_id.clone(),
                upstream: binding.upstream.clone(),
                default_for_authentication: true,
                authentication: Some(catalog::api_destination::Authentication::CredentialRole(Box::new(role))),
                ..Default::default()
            }],
            restrictions: types::HttpRequestRestrictions { rules }.into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let definition_bytes = definition.encode_to_vec();
    let mut command = catalog::PublishConnectorRelease {
        definition: definition.into(),
        definition_digest: digest(&definition_bytes).into(),
        definition_bytes,
        ..Default::default()
    };
    command.release_id.get_or_insert_default().value = "one".into();
    command
        .resource_parent
        .get_or_insert_default()
        .connector_id
        .get_or_insert_default()
        .value = connector.into();
    Ok(command)
}

async fn published(
    runtime: &ConnectorRuntime,
    command: &catalog::PublishConnectorRelease,
    create: bool,
) -> Result<(), ()> {
    let read = || runtime.load_release(&command.resource_parent, &command.release_id.value);
    let (mut state, _) = read().await.map_err(|_| ())?;
    if create && state.present().is_none() {
        runtime
            .publish_release(&PublishRelease::try_from(command.clone()).map_err(|_| ())?)
            .await
            .map_err(|_| ())?;
        state = read().await.map_err(|_| ())?.0;
    }
    let release = state.present().ok_or(())?;
    (release.standing.as_known() == Some(catalog::ConnectorReleaseStanding::Published)
        && release.definition == command.definition
        && release.definition_bytes == command.definition_bytes
        && release.definition_digest == command.definition_digest
        && release.resource_parent == command.resource_parent
        && release.release_id == command.release_id)
        .then_some(())
        .ok_or(())
}

async fn activate(runtime: &ConnectorRuntime, expected: &Connection, claim: Option<&Claim>) -> Result<(), ()> {
    let revision = runtime
        .reserve_connection(
            &ReserveConnection::try_from(connection::ReserveConnection {
                connection_id: expected.id.clone(),
                resource_parent: expected.resource_parent.clone(),
                owner: expected.owner.clone(),
                connector_release_ref: expected.connector_release_ref.clone(),
                provider_app_ref: expected.provider_app_ref.clone(),
            })
            .map_err(|_| ())?,
        )
        .await
        .map_err(|_| ())?;
    if let Some(claim) = claim {
        Box::pin(claim.bind()).await?;
    }
    runtime
        .update_connection(
            &UpdateConnection::try_from(connection::ActivateConnection {
                connection_id: expected.id.clone(),
                resource_parent: expected.resource_parent.clone(),
                configuration: expected.configuration.clone(),
                authorization: expected.authorization.clone(),
                ..Default::default()
            })
            .map_err(|_| ())?,
            revision,
        )
        .await
        .map_err(|_| ())?;
    Ok(())
}

impl Route<'_> {
    pub async fn enroll(
        &self,
        js: &async_nats::jetstream::Context,
        runtime: &ConnectorRuntime,
        broker: &NativeBrokerFixture,
        create: bool,
    ) -> Result<(Connection, ConnectionGrant, Option<Claim>), ()> {
        let connector = if !self.durable {
            "test"
        } else if self.endpoint == Endpoint::Key {
            "openrouter"
        } else {
            "chatgpt"
        };
        let mut binding = types::ProxyBinding {
            relay_origin: self.origin.into(),
            transport_profile: types::HttpTransportProfile::ModelSseHttpsV1.into(),
            upstream: rule(self.endpoint).host,
            ..Default::default()
        };
        binding.binding_id.get_or_insert_default().value = "binding".into();
        binding.api_destination_id.get_or_insert_default().value = "api".into();
        binding.credential_role.get_or_insert_default().value = "access".into();
        let release = release(connector, &binding, self.endpoint)?;
        Box::pin(published(runtime, &release, create)).await?;
        let mut expected = Connection {
            lifecycle: connection::ConnectionLifecycle::Active.into(),
            connector_release_ref: types::ConnectorReleaseRef {
                resource_parent: release.resource_parent,
                release_id: release.release_id,
                definition_digest: release.definition_digest,
            }
            .into(),
            ..Default::default()
        };
        expected.id.get_or_insert_default().value = self.id.into();
        expected
            .resource_parent
            .get_or_insert_default()
            .project_id
            .get_or_insert_default()
            .value = "project".into();
        expected.owner.get_or_insert_default().owner =
            Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
                principal_id: types::PrincipalId {
                    value: self.person.principal_id().as_str().into(),
                }
                .into(),
            })));
        let app = expected.provider_app_ref.get_or_insert_default();
        app.provider_app_id.get_or_insert_default().value = self.identity.app_id().into();
        app.resource_parent.get_or_insert_default().scope = Some(types::provider_app_parent::Scope::Project(Box::new(
            expected.resource_parent.as_option().cloned().ok_or(())?,
        )));
        let config = expected.configuration.get_or_insert_default();
        let decoded = config.configuration.get_or_insert_default();
        decoded.contract_version = "1".into();
        decoded.connector_release_ref = expected.connector_release_ref.clone();
        decoded.provider_app_ref = expected.provider_app_ref.clone();
        decoded.actor_subject_kind = types::ProviderSubjectKind::User.into();
        decoded.authentication.get_or_insert_default().method = Some(
            connection::authentication::Method::OauthAuthorizationGrant(Box::default()),
        );
        config.configuration_bytes = decoded.encode_to_vec();
        config.configuration_digest = digest(&config.configuration_bytes).into();
        let auth = expected.authorization.get_or_insert_default();
        auth.authorization_generation = 1;
        auth.attempt_id.get_or_insert_default().value = "attempt-1".into();
        auth.granted_authority = self.granted_authority.clone().into();
        let mut credential = types::CredentialBinding {
            binding_generation: 1,
            role: binding.credential_role.clone(),
            ..Default::default()
        };
        credential.secret_ref.get_or_insert_default().id = if self.durable {
            durable_secret_ref(self.id)
        } else {
            "B".repeat(43)
        };
        auth.bindings.push(credential);
        let claim = if self.endpoint == Endpoint::Key {
            None
        } else {
            let account = Box::pin(broker.provider_account(&expected)).await?;
            let id = trogon_connector_control::provider_account_claims::claim_id_for_fingerprint(&account.fingerprint)
                .ok_or(())?;
            let authorization = expected.authorization.get_or_insert_default();
            authorization.provider_account = account.into();
            authorization.account_claim_id = id.into();
            Some(Claim::open(js, &expected).await?)
        };
        Box::pin(durable_connection(runtime, &expected, create, claim.as_ref())).await?;

        // This describes a requested route only. No grant identity, expiry,
        // permit reference or activated lifecycle is allocated here.
        let mut grant = ConnectionGrant {
            resource_parent: expected.resource_parent.clone(),
            ..Default::default()
        };
        let terms = grant.terms.get_or_insert_default();
        terms.connection_ref = types::ConnectionRef {
            resource_parent: expected.resource_parent.clone(),
            connection_id: expected.id.clone(),
            configuration_digest: expected.configuration.configuration_digest.clone(),
            connector_release_ref: expected.connector_release_ref.clone(),
        }
        .into();
        terms.resource_parent = expected.resource_parent.clone();
        terms.authorization_generation = expected.authorization.authorization_generation;
        terms.proxy_binding = binding.into();
        terms.authority_ceiling = types::AuthorityCeiling {
            scopes: expected.authorization.granted_authority.scopes.clone(),
            http_requests: types::HttpRequestRestrictions {
                rules: vec![rule(self.endpoint)],
            }
            .into(),
        }
        .into();
        terms.confirmation_key_thumbprint = types::Digest {
            algorithm: "sha256".into(),
            value: URL_SAFE_NO_PAD.decode(self.signer.key_id()).map_err(|_| ())?,
        }
        .into();
        terms.holder = Some(grants::connection_grant_terms::Holder::Workload(Box::new(
            grants::WorkloadHolder {
                principal: WorkloadPrincipal {
                    role: WorkloadRole::LlmGateway.into(),
                    tenant: "tenant".into(),
                    project: expected.resource_parent.project_id.value.clone(),
                    spiffe_id: self.identity.spiffe_id().into(),
                    ..Default::default()
                }
                .into(),
                purpose: WorkloadPurpose::ModelInference.into(),
                ..Default::default()
            },
        )));
        Ok((expected, grant, claim))
    }
}

pub(super) async fn durable_connection(
    runtime: &ConnectorRuntime,
    expected: &Connection,
    create: bool,
    claim: Option<&Claim>,
) -> Result<(), ()> {
    if create {
        Box::pin(activate(runtime, expected, claim)).await?;
    }
    if let Some(claim) = claim {
        claim.verify().await?;
    }
    let (state, _) = runtime
        .load_connection(&expected.resource_parent, &expected.id.value)
        .await
        .map_err(|_| ())?;
    if state.present() != Some(expected) {
        tracing::warn!(
            check = "provider binding",
            "Stored enrollment disagrees with the current binding"
        );
        return Err(());
    }
    Ok(())
}
