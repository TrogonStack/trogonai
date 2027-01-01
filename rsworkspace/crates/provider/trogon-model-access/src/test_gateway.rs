//! Synthetic personal OAuth history shared by protocol and process tests.
#![allow(clippy::unwrap_used)]
use crate::provider_connection::validation::session::oauth::{GatewaySelection, PersonalProtocol, PersonalRoute};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use trogon_secrets_client::TenantAccount;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::{
    connections::{
        state::v1alpha1::Connection,
        v1alpha1::{ConnectionLifecycle, authentication},
    },
    grants::{state::v1alpha1::ConnectionGrant, v1alpha1 as grants_v1},
};
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicyRuleKind, policy_subject};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;

mod constants;
use constants::{MESSAGES_MODEL, RESPONSES_MODEL};

pub fn test_histories(
    tenant: &TenantAccount,
    seed: [u8; 32],
    protocol: PersonalProtocol,
) -> (Connection, ConnectionGrant) {
    let key = trogon_connector_relay::RelayConfirmationKey::from_seed(seed).unwrap();
    histories(tenant, key.key_id(), protocol)
}

pub fn account(tenant: &TenantAccount, project: &str, protocol: PersonalProtocol) -> (Connection, PersonalRoute) {
    let mut current = Connection::default();
    current
        .resource_parent
        .get_or_insert_default()
        .project_id
        .get_or_insert_default()
        .value = project.into();
    current.id.get_or_insert_default().value = "personal".into();
    current.owner.get_or_insert_default().owner =
        Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId {
                value: "fixture".into(),
            }
            .into(),
        })));
    current.lifecycle = ConnectionLifecycle::Active.into();
    let release = current.connector_release_ref.get_or_insert_default();
    release
        .resource_parent
        .get_or_insert_default()
        .connector_id
        .get_or_insert_default()
        .value = match protocol {
        PersonalProtocol::Responses => "responses".into(),
        PersonalProtocol::Messages => "messages".into(),
    };
    release.release_id.get_or_insert_default().value = "v1".into();
    release.definition_digest = types::Digest {
        algorithm: "sha256".into(),
        value: vec![1; 32],
    }
    .into();
    let app = current.provider_app_ref.get_or_insert_default();
    app.provider_app_id.get_or_insert_default().value = "app".into();
    app.resource_parent.get_or_insert_default().scope = Some(types::provider_app_parent::Scope::Project(Box::new(
        current.resource_parent.as_option().unwrap().clone(),
    )));
    let config = current.configuration.get_or_insert_default();
    let decoded = config.configuration.get_or_insert_default();
    decoded.contract_version = "1".into();
    decoded.provider_app_ref = app.clone().into();
    decoded.connector_release_ref = current.connector_release_ref.clone();
    decoded.actor_subject_kind = types::ProviderSubjectKind::User.into();
    decoded.authentication.get_or_insert_default().method =
        Some(authentication::Method::OauthAuthorizationGrant(Box::default()));
    config.configuration_bytes = decoded.encode_to_vec();
    config.configuration_digest = types::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(&config.configuration_bytes).to_vec(),
    }
    .into();
    let auth = current.authorization.get_or_insert_default();
    auth.authorization_generation = 1;
    auth.account_claim_id.get_or_insert_default().value = "claim".into();
    auth.attempt_id.get_or_insert_default().value = "consent".into();
    let account = auth.provider_account.get_or_insert_default();
    account.subject_kind = types::ProviderSubjectKind::User.into();
    account.fingerprint = types::ProviderAccountFingerprint {
        generation: 1,
        value: vec![3; 32],
    }
    .into();
    let mut credential = types::CredentialBinding {
        binding_generation: 1,
        ..Default::default()
    };
    credential.secret_ref.get_or_insert_default().id = "B".repeat(43);
    credential.role.get_or_insert_default().value = "access".into();
    let mut binding = types::ProxyBinding {
        credential_role: credential.role.clone(),
        relay_origin: "https://relay.example.invalid".into(),
        transport_profile: types::HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
        ..Default::default()
    };
    binding.binding_id.get_or_insert_default().value = "binding".into();
    binding.api_destination_id.get_or_insert_default().value = "api".into();
    let upstream = binding.upstream.get_or_insert_default();
    upstream.host = "api.example.invalid".into();
    upstream.port = 443;
    auth.bindings.push(credential);
    let route = PersonalRoute {
        tenant: tenant.clone(),
        model: match protocol {
            PersonalProtocol::Responses => RESPONSES_MODEL.into(),
            PersonalProtocol::Messages => MESSAGES_MODEL.into(),
        },
        protocol,
        binding,
        app: app.clone(),
        connection: types::ConnectionRef {
            connection_id: current.id.clone(),
            configuration_digest: config.configuration_digest.clone(),
            connector_release_ref: current.connector_release_ref.clone(),
            resource_parent: current.resource_parent.clone(),
        },
    };
    (current, route)
}

pub fn selection() -> GatewaySelection {
    GatewaySelection {
        protocol: PersonalProtocol::Messages,
        tenant_node: "tenant".into(),
        spiffe_id: "spiffe://example.test/gateway/one".into(),
        project: "project".into(),
        connection: "personal".into(),
        revision: 7,
        provider_app: "app".into(),
        grant: "grant".into(),
        relay_ca_pem: None,
        relay_origin: "https://relay.example.invalid".into(),
        upstream_host: "api.example.invalid".into(),
        model: MESSAGES_MODEL.into(),
    }
}

pub fn histories(tenant: &TenantAccount, key_id: &str, protocol: PersonalProtocol) -> (Connection, ConnectionGrant) {
    let chosen = selection();
    let (connection, mut route) = account(tenant, &chosen.project, protocol);
    route.binding.transport_profile = types::HttpTransportProfile::ModelSseHttpsV1.into();
    let mut grant = ConnectionGrant {
        resource_parent: connection.resource_parent.clone(),
        lifecycle: grants_v1::ConnectionGrantLifecycle::Activated.into(),
        ..Default::default()
    };
    grant.grant_id.get_or_insert_default().value = chosen.grant;
    let terms = grant.terms.get_or_insert_default();
    terms.connection_ref = route.connection.into();
    terms.resource_parent = connection.resource_parent.clone();
    terms.authorization_generation = connection.authorization.authorization_generation;
    terms.mode = types::ConnectionUseMode::HttpProxy.into();
    terms.audience = grants_v1::ConnectionGrantAudience::HttpProxy.into();
    let restrictions = terms
        .authority_ceiling
        .get_or_insert_default()
        .http_requests
        .get_or_insert_default();
    let paths: &[&str] = match protocol {
        PersonalProtocol::Responses => &["/v1/responses"],
        PersonalProtocol::Messages => &["/v1/messages", "/v1/messages/count_tokens"],
    };
    for &path in paths {
        restrictions.rules.push(types::HttpRequestRule {
            host: route.binding.upstream.clone(),
            methods: vec![types::HttpMethod::Post.into()],
            path_prefix: path.into(),
        });
    }
    terms.proxy_binding = route.binding.into();
    let permit = terms.admitting_permit_ref.get_or_insert_default();
    permit.kind = PolicyRuleKind::ConnectionPermission.into();
    permit.stream_revision = 1;
    permit.subject.get_or_insert_default().subject =
        Some(policy_subject::Subject::Workload(WorkloadRole::LlmGateway.into()));
    terms.expires_at.get_or_insert_default().seconds =
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 + 90;
    terms.confirmation_key_thumbprint = types::Digest {
        algorithm: "sha256".into(),
        value: URL_SAFE_NO_PAD.decode(key_id).unwrap(),
    }
    .into();
    let mut holder = grants_v1::WorkloadHolder {
        purpose: WorkloadPurpose::ModelInference.into(),
        ..Default::default()
    };
    let principal = holder.principal.get_or_insert_default();
    principal.role = WorkloadRole::LlmGateway.into();
    principal.spiffe_id = chosen.spiffe_id;
    principal.tenant = chosen.tenant_node;
    principal.project = chosen.project;
    terms.holder = Some(grants_v1::connection_grant_terms::Holder::Workload(Box::new(holder)));
    (connection, grant)
}
